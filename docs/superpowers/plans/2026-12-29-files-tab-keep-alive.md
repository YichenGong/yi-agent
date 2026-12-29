# Files Tab Keep-Alive Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Keep `FileExplorerPane` mounted via CSS `hidden` while the `"files"` workspace tab remains open in `ThreadDetailPanel`, preserving expanded directories, directory cache, filter input, hidden-files toggle, and scroll position across tab switches within the same session.

**Architecture:** Mirror the existing keep-alive host pattern already used by `LivePreviewPanel` (`showPreviewHost`) and `FileTabPane` (`fileTabs`) in `ThreadDetailPanel.tsx`. Add an optional `active?: boolean` prop to `FileExplorerPane` so hidden instances disable window-level drag-and-drop targeting (`useDragDropTarget`).

**Tech Stack:** React 19, TypeScript, Tailwind CSS, Vitest, `@testing-library/react`.

## Global Constraints

- Scope is strictly `desktop`: do not modify Rust crates or lift file-tree state into `App` / `useWorkspaceTabs` / `localStorage`.
- `FileExplorerPaneProps.active` must be optional and default to `true` so all existing callers and tests remain backward-compatible.
- Follow TDD: write each failing test first, run it to confirm the expected failure, then apply the minimal production change and re-run.
- Use conventional commits (first line <= 72 chars) without `Co-Authored-By: Claude ...`.

---

### Task 1: Gate `FileExplorerPane` External Drag-Drop on `active`

**Files:**
- Modify: `desktop/src/components/files/FileExplorerPane.tsx:53-65,192-198,624`
- Test: `desktop/src/components/files/FileExplorerPane.test.tsx`

**Interfaces:**
- Consumes: `useDragDropTarget` from `desktop/src/contexts/DragDropContext.tsx`
- Produces: `FileExplorerPaneProps.active?: boolean` (defaults to `true`) on `FileExplorerPane` in `desktop/src/components/files/FileExplorerPane.tsx`

- [x] **Step 1: Inspect existing drag-drop tests in `FileExplorerPane.test.tsx`**

Read the external drag-drop test section of `desktop/src/components/files/FileExplorerPane.test.tsx` to match the existing `DragDropProvider` helper and assertions:

```bash
rg -n "DragDropProvider|importExternal|onDrop" desktop/src/components/files/FileExplorerPane.test.tsx
```

- [x] **Step 2: Write the failing test in `desktop/src/components/files/FileExplorerPane.test.tsx`**

Add a test case inside the external drag-drop `describe` block (reusing the file's existing mock backend / `DragDropProvider` setup) asserting that when `FileExplorerPane` is rendered with `active={false}`, dispatching a window drop event over the tree surface does **not** invoke `thread/fs/importExternal`:

```tsx
it("active 为 false 时禁用窗口级外部拖放目标，不触发导入", async () => {
  // Reuse the file's existing external-drop test setup (subscribe capture, backend call,
  // DragDropProvider wrapping <FileExplorerPane threadId="t1" call={call} onOpenFile={vi.fn()} active={false} />).
  // Wait for root listing to finish, stub tree surface getBoundingClientRect() to cover (50, 50),
  // dispatch a drop event at { x: 50, y: 50 } with paths: ["/tmp/external.txt"],
  // and assert no `thread/fs/importExternal` RPC was issued.
});
```

*(Note to implementer: match the exact helper names already defined in `FileExplorerPane.test.tsx` from Step 1 so the test compiles cleanly with zero new helpers.)*

- [x] **Step 3: Run test to verify it fails**

Run:
```bash
cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx -t "active 为 false"
```
Expected: FAIL because `active` is not yet accepted/checked in `FileExplorerPane` and `thread/fs/importExternal` is called.

- [x] **Step 4: Implement `active?: boolean` in `FileExplorerPane.tsx`**

1. In `desktop/src/components/files/FileExplorerPane.tsx:53-65`, add `active?: boolean` to `FileExplorerPaneProps`:

```tsx
export interface FileExplorerPaneProps {
  /** 当前会话 id；`thread/fs/list` 以它的 cwd 为根。 */
  threadId: string;
  /** 与 App 其余部分共用的 RPC 调用签名。 */
  call: RpcCall;
  /**
   * 面板当前是否可见（保活宿主在切到其他标签时传 `false`）。
   * 不可见时禁用窗口级外部拖放路由，避免隐藏的树截获拖入事件。
   */
  active?: boolean;
  /** 点文件行时触发；参数是相对线程 cwd、以 `/` 分隔的路径。 */
  onOpenFile: (path: string) => void;
  /**
   * 条目搬动成功后触发（参数都是相对线程 cwd 的路径）。
   * 上层的「文件」标签据此重映射已打开的文件标签路径。
   */
  onEntryMoved?: (fromPath: string, toPath: string) => void;
}
```

2. Destructure `active = true` in `FileExplorerPane` (`FileExplorerPane.tsx:192-198`):

```tsx
export function FileExplorerPane({
  threadId,
  call,
  active = true,
  onOpenFile,
  onEntryMoved,
}: FileExplorerPaneProps) {
```

3. Gate `dragDropEnabled` (`FileExplorerPane.tsx:624`):

```ts
  const dragDropEnabled = active && !noWorkspace && error === null && threadId !== "";
```

- [x] **Step 5: Run `FileExplorerPane.test.tsx` to verify it passes**

Run:
```bash
cd desktop && npx vitest run src/components/files/FileExplorerPane.test.tsx
```
Expected: PASS (all tests in `FileExplorerPane.test.tsx`, 0 failures).

- [x] **Step 6: Commit Task 1**

```bash
git add desktop/src/components/files/FileExplorerPane.tsx desktop/src/components/files/FileExplorerPane.test.tsx
git commit -m "fix(desktop): gate FileExplorerPane drag-drop target on active prop"
```

---

### Task 2: Keep `FileExplorerPane` Alive in `ThreadDetailPanel` While `"files"` Tab Is Open

**Files:**
- Modify: `desktop/src/components/ThreadDetailPanel.tsx:398-402,593-610`
- Test: `desktop/src/components/ThreadDetailPanel.test.tsx`

**Interfaces:**
- Consumes: `FileExplorerPane` with `active?: boolean` from Task 1 (`desktop/src/components/files/FileExplorerPane.tsx`)
- Produces: `[data-files-pane-host]` keep-alive wrapper in `ThreadDetailPanel` (`desktop/src/components/ThreadDetailPanel.tsx`)

- [x] **Step 1: Write failing tests in `desktop/src/components/ThreadDetailPanel.test.tsx`**

Add a new `describe` (or test cases in section 3 of `ThreadDetailPanel.test.tsx`) covering:
1. **State preserved across tab switches**:
   - Open `"files"` tab via `fireEvent.click(card("files"))`.
   - Expand `"docs"` directory by clicking `[data-fs-path="docs"]` and wait for `[data-fs-path="docs/guide.md"]` to appear.
   - Type a filter query (e.g. `"guide"`) into the file explorer filter input.
   - Record the count of `thread/fs/list` calls so far.
   - Click `[data-fs-path="docs/guide.md"]` to open the file tab (`activeTab` switches to `guide.md`).
   - Verify `[data-files-pane-host]` is still in the DOM with class `hidden`.
   - Click back to the `"文件"` tab (`fireEvent.click(screen.getByRole("tab", { name: "文件" }))`).
   - Assert `[data-files-pane-host]` no longer has class `hidden`, `[data-fs-path="docs/guide.md"]` is still rendered (directory stayed expanded), the filter input still has value `"guide"`, and `callsOf(backend.calls, "thread/fs/list").length` did **not** increase.
2. **Unmount when `"files"` tab is closed**:
   - Open `"files"` tab, wait for root entries, verify `[data-files-pane-host]` exists.
   - Close the `"files"` tab via its close button.
   - Assert `document.querySelector("[data-files-pane-host]")` is `null`.
   - Re-open `"files"` tab from the launcher card and verify a fresh `thread/fs/list` call for `path: ""` is issued.

```tsx
it("切到文件标签再切回「文件」标签时保留展开目录与过滤词，且不重复列举", async () => {
  const backend = makeBackend({
    "thread/fs/list": (params) => {
      const dir = String(params.path ?? "");
      if (dir === "") {
        return {
          rootPath: "/repo",
          entries: [
            { name: "docs", path: "docs", isDir: true, size: 0, modifiedMs: 1 },
            readmeEntry(),
          ],
        };
      }
      if (dir === "docs") {
        return {
          rootPath: "/repo",
          entries: [
            { name: "guide.md", path: "docs/guide.md", isDir: false, size: 10, modifiedMs: 1 },
          ],
        };
      }
      return { rootPath: "/repo", entries: [] };
    },
    "thread/fs/readText": () => ({
      path: "docs/guide.md",
      content: "# Guide\n",
      modifiedMs: 1,
      size: 8,
    }),
  });

  renderPanel({ call: backend.call });

  fireEvent.click(card("files"));
  const docsRow = await waitFor(() => {
    const node = document.querySelector<HTMLElement>('[data-fs-path="docs"]');
    if (!node) throw new Error("docs row not rendered");
    return node;
  });
  fireEvent.click(docsRow);

  const guideRow = await waitFor(() => {
    const node = document.querySelector<HTMLElement>('[data-fs-path="docs/guide.md"]');
    if (!node) throw new Error("docs/guide.md row not rendered");
    return node;
  });

  const filterInput = screen.getByRole("searchbox") as HTMLInputElement;
  fireEvent.change(filterInput, { target: { value: "guide" } });
  expect(filterInput.value).toBe("guide");

  const listCountBeforeSwitch = callsOf(backend.calls, "thread/fs/list").length;

  fireEvent.click(guideRow);
  await waitFor(() =>
    expect(screen.getByRole("tab", { name: "guide.md" }).getAttribute("aria-selected")).toBe("true"),
  );

  const hostWhileHidden = document.querySelector<HTMLElement>("[data-files-pane-host]");
  expect(hostWhileHidden).not.toBeNull();
  expect(hostWhileHidden!.className).toContain("hidden");

  fireEvent.click(screen.getByRole("tab", { name: "文件" }));
  await waitFor(() =>
    expect(screen.getByRole("tab", { name: "文件" }).getAttribute("aria-selected")).toBe("true"),
  );

  const hostAfterReturn = document.querySelector<HTMLElement>("[data-files-pane-host]");
  expect(hostAfterReturn).not.toBeNull();
  expect(hostAfterReturn!.className).not.toContain("hidden");
  expect(document.querySelector('[data-fs-path="docs/guide.md"]')).not.toBeNull();
  expect((screen.getByRole("searchbox") as HTMLInputElement).value).toBe("guide");
  expect(callsOf(backend.calls, "thread/fs/list")).toHaveLength(listCountBeforeSwitch);
});

it("关闭「文件」标签时卸载文件树，再次打开时重新挂载并列举根目录", async () => {
  const backend = makeBackend({
    "thread/fs/list": () => ({
      rootPath: "/repo",
      entries: [readmeEntry()],
    }),
  });

  renderPanel({ call: backend.call });

  fireEvent.click(card("files"));
  await waitFor(() =>
    expect(document.querySelector('[data-fs-path="README.md"]')).not.toBeNull(),
  );
  expect(document.querySelector("[data-files-pane-host]")).not.toBeNull();
  expect(callsOf(backend.calls, "thread/fs/list")).toHaveLength(1);

  const filesTabWrapper = document.querySelector<HTMLElement>('[data-tab-kind="files"]')!;
  const closeBtn = filesTabWrapper.querySelector<HTMLButtonElement>("button:last-of-type")!;
  fireEvent.click(closeBtn);

  await waitFor(() => expect(document.querySelector("[data-files-pane-host]")).toBeNull());

  fireEvent.click(card("files"));
  await waitFor(() => expect(callsOf(backend.calls, "thread/fs/list")).toHaveLength(2));
});
```

*(Note to implementer: verify the filter input role in `FileExplorerPane.tsx` — if it is `type="text"` rather than `type="search"`, use `getByRole("textbox")` or `querySelector('input[placeholder]')` accordingly.)*

- [x] **Step 2: Run the new tests to verify they fail**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx -t "保留展开目录与过滤词|关闭「文件」标签时卸载文件树"
```
Expected: FAIL because `[data-files-pane-host]` does not exist and `FileExplorerPane` currently unmounts on tab switch.

- [x] **Step 3: Implement keep-alive host in `ThreadDetailPanel.tsx`**

1. Near `desktop/src/components/ThreadDetailPanel.tsx:398-401`, derive `filesTabOpen`:

```tsx
  const fileTabs = tabs.filter((tab): tab is FileWorkspaceTab => tab.kind === "file");
  const filesTabOpen = tabs.some((tab) => tab.kind === "files");
  const previewTabOpen = tabs.some((tab) => tab.kind === "preview");
  const showPreviewHost = livePreviewEnabled && previewProps !== undefined && previewTabOpen;
  const activeKind = activeTab.kind;
```

2. Right after `fileTabs.map(...)` (line 591), add the keep-alive host for `"files"` and remove the `activeKind === "files"` branch from the ternary chain (lines 601-609):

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

        {activeKind === "new_tab" ? (
          <WorkspaceNewTab
            onSelect={(kind) => openSingletonTab(kind)}
            showInference={inferenceTelemetryEnabled}
            showPreview={livePreviewEnabled}
            activeSubagentCount={activeCount}
            activeProcessCount={activeProcesses}
          />
        ) : activeKind === "subagents" ? (
```

3. Update the now-outdated comment in `desktop/src/components/ThreadDetailPanel.test.tsx:1198`:
   Replace:
   `// 打开文件后活动标签变成文件标签、文件树被换下（切回来是新挂载的树，需重新列举）。`
   With:
   `// 打开文件后活动标签变成文件标签、文件树隐藏保活；切回「文件」标签后继续拖拽。`

- [x] **Step 4: Run tests and typecheck to verify everything passes**

Run:
```bash
cd desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx src/components/files/FileExplorerPane.test.tsx && npx tsc --noEmit && npm test
```
Expected: All Vitest suites pass with 0 failures and `tsc --noEmit` exits 0.

- [x] **Step 5: Commit Task 2**

```bash
git add desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/ThreadDetailPanel.test.tsx
git commit -m "fix(desktop): keep FileExplorerPane mounted while files tab is open"
```
