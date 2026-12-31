# Preserve Draft Content on Workspace Browse Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Preserve unsent draft text, inline links, attachments, quotes, and draft options when a user chooses a working directory via the sidebar "Add workspace" button or the `Cmd+O` shortcut while in draft mode (including first-time use with `cwd === null`).

**Architecture:** Separate the "workspace added via browse" intent from "start a brand-new blank thread in a specific workspace". Add `adoptBrowsedWorkspace(cwd)` to `useDraftThreadLifecycle` so active drafts (and stashed `cwd === null` drafts) receive the newly chosen `cwd` in place without clearing draft content, while keeping `enterDraftThread(preferredCwd)` unchanged for workspace context-menu "New thread here". Wire `onWorkspaceBrowsed` through `useThreadMutations` and `App.tsx` for both local native directory picking (`onBrowse`) and remote/browser directory picking (`selectRemoteDir`).

**Tech Stack:** React 19, TypeScript, Vitest + Testing Library (`jsdom`).

## Global Constraints

- Spec: `docs/superpowers/specs/2026-12-31-draft-workspace-browse-preserve-design.md`.
- Keep `enterDraftThread(preferredCwd)` behavior unchanged for workspace context-menu "New thread here" (`onNew(workspace)`): it MUST still clear previous draft content and `__draft__` attachments/quotes.
- Keep `onNew()` (sidebar "+ 新建会话" / `Cmd+N`), `WorkspaceBubble` select/browse, and `submitDraftThread` (`ensureDraftCwd`) behavior unchanged.
- Do NOT modify `MainLayout.tsx:816`'s composer `disabled` condition, `MessageInput.tsx`, `WorkspaceBubble.tsx`, i18n copy, or Rust backend.
- When directory picking is cancelled or `workspace/add` fails, draft state MUST remain untouched.
- Update `docs/project-management/desktop.md` and `docs/project-management/README.md` in the same branch/PR when completing the implementation.

---

### Task 1: Add `adoptBrowsedWorkspace` to `useDraftThreadLifecycle` with unit tests

**Files:**
- Modify: `desktop/src/hooks/useDraftThreadLifecycle.ts:185-245`, `desktop/src/hooks/useDraftThreadLifecycle.ts:304-335`
- Test: `desktop/src/hooks/useDraftThreadLifecycle.test.tsx:915-939`

**Interfaces:**
- Produces:
  - `adoptBrowsedWorkspace: (cwd: string) => void` returned from `useDraftThreadLifecycle` (in `desktop/src/hooks/useDraftThreadLifecycle.ts`).

- [ ] **Step 1: Write failing unit tests in `desktop/src/hooks/useDraftThreadLifecycle.test.tsx`**

At the end of `desktop/src/hooks/useDraftThreadLifecycle.test.tsx` (inside the outer `describe("useDraftThreadLifecycle", ...)` block, right after `describe("selectDraftWorkspace", ...)` around line 938), add:

```tsx
  describe("adoptBrowsedWorkspace", () => {
    it("fills cwd on an active workspace-less draft while preserving text, links, options, attachments and quotes", () => {
      const sampleQuote: PendingQuote = {
        id: "q1",
        itemId: "i1",
        text: "quoted snippet",
        textOffset: 0,
      };
      const sampleLink = {
        id: "l1",
        start: 0,
        end: 5,
        label: "docs",
        url: "https://example.com/docs",
      };
      const h = makeHarness({
        workspaces: [{ path: "/picked", exists: true }],
        initialDraft: {
          cwd: null,
          mode: "yolo",
          modelRef: "model-b",
          reasoningEffort: "high",
          text: "@docs very long first-time instruction",
          links: [sampleLink],
          persistentMode: true,
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/spec.pdf" })],
        },
        initialPendingQuotes: {
          [DRAFT_ATTACHMENT_KEY]: [sampleQuote],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.adoptBrowsedWorkspace("/picked"));

      expect(h.draftThreadRef.current).toEqual({
        cwd: "/picked",
        mode: "yolo",
        modelRef: "model-b",
        reasoningEffort: "high",
        text: "@docs very long first-time instruction",
        links: [sampleLink],
        persistentMode: true,
      });
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/spec.pdf" }),
      ]);
      expect(h.pendingQuotes.current[DRAFT_ATTACHMENT_KEY]).toEqual([sampleQuote]);
      expect(h.setDraftError).toHaveBeenLastCalledWith(null);
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/picked");
    });

    it("switches cwd on an active draft that already has a workspace without clearing its content", () => {
      const h = makeHarness({
        workspaces: [
          { path: "/old", exists: true },
          { path: "/new", exists: true },
        ],
        initialDraft: {
          cwd: "/old",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "keep my prompt",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/a.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.adoptBrowsedWorkspace("/new"));

      expect(h.draftThreadRef.current?.cwd).toBe("/new");
      expect(h.draftThreadRef.current?.text).toBe("keep my prompt");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/a.pdf" }),
      ]);
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/new");
    });

    it("restores a stashed workspace-less draft and binds the browsed cwd", () => {
      const h = makeHarness({
        workspaces: [{ path: "/picked", exists: true }],
        initialDraft: {
          cwd: null,
          mode: "yolo",
          modelRef: "m1",
          reasoningEffort: "low",
          text: "stashed without cwd",
          links: [],
          persistentMode: true,
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/stash.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      expect(h.draftThreadRef.current).toBeNull();

      act(() => result.current.adoptBrowsedWorkspace("/picked"));

      expect(h.draftThreadRef.current).toEqual({
        cwd: "/picked",
        mode: "yolo",
        modelRef: "m1",
        reasoningEffort: "low",
        text: "stashed without cwd",
        links: [],
        persistentMode: true,
      });
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([
        attachment({ path: "/stash.pdf" }),
      ]);
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/picked");
    });

    it("does not carry a stashed draft bound to another workspace into a newly browsed workspace", () => {
      const h = makeHarness({
        workspaces: [
          { path: "/w", exists: true },
          { path: "/other", exists: true },
        ],
        initialDraft: {
          cwd: "/w",
          mode: "normal",
          modelRef: null,
          reasoningEffort: null,
          text: "belongs to /w",
          links: [],
        },
        initialPending: {
          [DRAFT_ATTACHMENT_KEY]: [attachment({ path: "/w.pdf" })],
        },
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.leaveDraftThread());
      act(() => result.current.adoptBrowsedWorkspace("/other"));

      expect(h.draftThreadRef.current?.cwd).toBe("/other");
      expect(h.draftThreadRef.current?.text).toBe("");
      expect(h.pending.current[DRAFT_ATTACHMENT_KEY]).toEqual([]);
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/other");
    });

    it("opens a fresh draft and remembers cwd when no active or stashed draft exists", () => {
      const h = makeHarness({
        workspaces: [{ path: "/picked", exists: true }],
      });
      const { result } = renderHook(() => useDraftThreadLifecycle(h.deps));

      act(() => result.current.adoptBrowsedWorkspace("/picked"));

      expect(h.draftThreadRef.current).toMatchObject({
        cwd: "/picked",
        text: "",
        links: [],
      });
      expect(readDefaults(LOCAL_SLOT).cwd).toBe("/picked");
    });
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/useDraftThreadLifecycle.test.tsx -t "adoptBrowsedWorkspace"`
Expected: FAIL (`result.current.adoptBrowsedWorkspace is not a function`).

- [ ] **Step 3: Implement `adoptBrowsedWorkspace` in `desktop/src/hooks/useDraftThreadLifecycle.ts`**

1. Update the comment on `enterDraftThread` (`desktop/src/hooks/useDraftThreadLifecycle.ts:189-190`) to clarify that explicit `preferredCwd` is for workspace context-menu "New thread here" (not "+ 添加工作区"):

```ts
   * - 显式 `preferredCwd`（工作区右键「New thread here」）：
   *   清空暂存草稿与旧附件/引用，按指定工作区开空白草稿；
```

2. Right after `selectDraftWorkspace` (around line 307), add `adoptBrowsedWorkspace`:

```ts
  /**
   * 侧栏「添加工作区」或快捷键打开目录选定 `cwd` 后的草稿落位：
   * - 当前已在草稿态：就地回填/切换 `cwd` 并记忆，完整保留正文、链接、附件、引用与草稿选项；
   * - 当前不在草稿态，但有未绑定工作区（`cwd === null`）的暂存草稿：恢复该草稿并回填 `cwd`；
   * - 其余场景（已有会话/看板/空态且无无目录暂存草稿）：记忆 `cwd` 并按既有路径进入该目录的空白草稿。
   */
  const adoptBrowsedWorkspace = (cwd: string): void => {
    if (draftThreadRef.current !== null) {
      changeDraftWorkspace(cwd);
      focusDraftNavigation();
      return;
    }
    const stashed = stashedDraftRef.current;
    if (stashed !== null && stashed.cwd === null) {
      stashedDraftRef.current = null;
      patchNewThreadDefaults(activeSlotRef.current, { cwd });
      const restored: DraftThread = { ...stashed, cwd };
      draftThreadRef.current = restored;
      setDraftThread(restored);
      focusDraftNavigation();
      return;
    }
    patchNewThreadDefaults(activeSlotRef.current, { cwd });
    enterDraftThread(cwd);
  };
```

3. Export `adoptBrowsedWorkspace` in the `return { ... }` object of `useDraftThreadLifecycle`.

- [ ] **Step 4: Run `useDraftThreadLifecycle` tests to verify they pass**

Run: `cd desktop && npx vitest run src/hooks/useDraftThreadLifecycle.test.tsx`
Expected: PASS (all existing and new tests green).

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/hooks/useDraftThreadLifecycle.ts desktop/src/hooks/useDraftThreadLifecycle.test.tsx
git commit -m "fix(desktop): add adoptBrowsedWorkspace to preserve draft content on browse"
```

---

### Task 2: Wire `onWorkspaceBrowsed` through `useThreadMutations` and `App.tsx`, add regression tests, and update project docs

**Files:**
- Modify: `desktop/src/hooks/useThreadMutations.ts:106-114`, `:198-203`, `:406-415`, `:494-505`
- Modify: `desktop/src/App.tsx:1597-1610`, `:2000-2011`
- Test: `desktop/src/hooks/useThreadMutations.test.tsx:530-592`
- Test: `desktop/src/App.test.tsx:14405-14415`
- Modify: `docs/project-management/desktop.md`
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes:
  - `adoptBrowsedWorkspace: (cwd: string) => void` from `useDraftThreadLifecycle` (Task 1).
- Produces:
  - Optional dependency `onWorkspaceBrowsed?: (cwd: string) => void` on `UseThreadMutationsDeps` in `desktop/src/hooks/useThreadMutations.ts`.

- [ ] **Step 1: Write failing tests in `desktop/src/hooks/useThreadMutations.test.tsx` and `desktop/src/App.test.tsx`**

1. In `desktop/src/hooks/useThreadMutations.test.tsx` (after the existing `onBrowse 本机选中目录后进入草稿预选该目录并加入工作区` test around line 559), add:

```tsx
  it("onBrowse 与 selectRemoteDir 优先调用 onWorkspaceBrowsed 而非 onEnterDraft，onNew(cwd) 仍走 onEnterDraft", async () => {
    vi.mocked(pluginDialogOpen).mockResolvedValueOnce("/picked");
    const onEnterDraft = vi.fn();
    const onWorkspaceBrowsed = vi.fn();
    const deps = makeDeps({ onEnterDraft, onWorkspaceBrowsed });
    requestSpy(deps).mockResolvedValue({ ok: true });
    const { result } = renderHook(() => useThreadMutations(deps));

    await act(async () => {
      await result.current.browseWorkspace();
    });
    expect(onWorkspaceBrowsed).toHaveBeenCalledWith("/picked");
    expect(onEnterDraft).not.toHaveBeenCalled();

    onWorkspaceBrowsed.mockClear();
    await act(async () => {
      await result.current.selectRemoteDir("/remote/picked");
    });
    expect(onWorkspaceBrowsed).toHaveBeenCalledWith("/remote/picked");
    expect(onEnterDraft).not.toHaveBeenCalled();

    onWorkspaceBrowsed.mockClear();
    await act(async () => {
      await result.current.onNew("/w");
    });
    expect(onEnterDraft).toHaveBeenCalledWith("/w");
    expect(onWorkspaceBrowsed).not.toHaveBeenCalled();
  });
```

2. In `desktop/src/App.test.tsx` (inside the draft home `describe` block, right before its closing `});` around line 14414), add:

```tsx
  it("preserves draft text and attachments when picking a first workspace via sidebar Add workspace or Cmd+O", async () => {
    state.threads = [];
    state.groupWorkspaces = [];
    state.dataSources["workspace/list"] = () => ({ workspaces: [] });
    state.picks = ["/first-proj", "/second-proj"];
    render(<App />);
    await waitFor(() => expect(document.querySelector("[data-sidebar-top]")).not.toBeNull());

    // 1. 首次使用无工作区：点「+ 新建会话」进入草稿态，输入长指令并拖入附件。
    await clickNewThread();
    expect(screen.getByRole("button", { name: "选择工作区" }).textContent).toContain("选择工作区");
    const longPrompt = "这是一段很长的首次使用指令\n包含多行要求与上下文";
    fireEvent.change(draftTextBox(), { target: { value: longPrompt } });
    const card = screen.getByTestId("composer-card");
    stubRect(card, { left: 0, top: 0, right: 400, bottom: 120 });
    await act(async () => {
      dragDrop.fn?.({
        payload: { type: "drop", paths: ["/tmp/spec.pdf"], position: { x: 10, y: 10 } },
      });
    });
    expect(draftTextBox().value).toBe(longPrompt);
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");

    // 2. 点击侧栏「添加工作区」选择 /first-proj：正文与附件必须原样保留，工作区气泡更新。
    fireEvent.click(document.querySelector<HTMLElement>("[data-sidebar-add-workspace]")!);
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "选择工作区" }).getAttribute("title")).toBe(
        "/first-proj",
      ),
    );
    expect(draftTextBox().value).toBe(longPrompt);
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");
    expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(false);

    // 3. 再按 Cmd+O 改选 /second-proj：正文与附件仍然保留。
    act(() => {
      document.dispatchEvent(
        new KeyboardEvent("keydown", { key: "o", metaKey: true, bubbles: true, cancelable: true }),
      );
    });
    await waitFor(() =>
      expect(screen.getByRole("button", { name: "选择工作区" }).getAttribute("title")).toBe(
        "/second-proj",
      ),
    );
    expect(draftTextBox().value).toBe(longPrompt);
    expect(screen.getByTestId("attachment-chips").textContent).toContain("spec.pdf");

    // 4. 点击发送：使用选中的 /second-proj 建会话并发送原指令。
    fireEvent.click(screen.getByRole("button", { name: /^send$/i }));
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/start")).toBe(true),
    );
    const startReq = clients[0].requests.find((r) => r.method === "thread/start")!;
    expect(startReq.params).toMatchObject({ cwd: "/second-proj" });
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "turn/start")).toBe(true),
    );
    const turnReq = clients[0].requests.find((r) => r.method === "turn/start")!;
    expect(turnReq.params).toMatchObject({
      input: expect.arrayContaining([{ type: "text", text: longPrompt }]),
    });
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/useThreadMutations.test.tsx src/App.test.tsx -t "onWorkspaceBrowsed|preserves draft text and attachments when picking a first workspace"`
Expected: FAIL (`onWorkspaceBrowsed` not called / `draftTextBox().value` becomes `""`).

- [ ] **Step 3: Wire `onWorkspaceBrowsed` in `desktop/src/hooks/useThreadMutations.ts` and `desktop/src/App.tsx`**

1. In `desktop/src/hooks/useThreadMutations.ts`:
   - Add `onWorkspaceBrowsed?: (cwd: string) => void;` to `UseThreadMutationsDeps` right after `onEnterDraft?: (preferredCwd?: string | null) => void;`.
   - Destructure `onWorkspaceBrowsed` from `deps`.
   - In `onBrowse` (around line 409):
     ```ts
     if (onWorkspaceBrowsed) {
       onWorkspaceBrowsed(dir);
       return;
     }
     if (onEnterDraft) {
       onEnterDraft(dir);
       return;
     }
     ```
   - In `selectRemoteDir` (around line 500):
     ```ts
     if (onWorkspaceBrowsed) {
       onWorkspaceBrowsed(path);
       return;
     }
     if (onEnterDraft) {
       onEnterDraft(path);
       return;
     }
     ```
2. In `desktop/src/App.tsx`:
   - Destructure `adoptBrowsedWorkspace` from `useDraftThreadLifecycle(...)` (around line 1608).
   - Pass `onWorkspaceBrowsed: adoptBrowsedWorkspace,` right next to `onEnterDraft: enterDraftThread,` in `useThreadMutations({...})` (around line 2007).

- [ ] **Step 4: Run targeted tests and typecheck to verify everything passes**

Run:
```bash
cd desktop && npx vitest run src/hooks/useDraftThreadLifecycle.test.tsx src/hooks/useThreadMutations.test.tsx src/App.test.tsx && npx tsc --noEmit
```
Expected: All tests PASS (including `re-entering draft (workspace right-click New thread here) clears previous draft attachments`) and `tsc --noEmit` exits 0.

- [ ] **Step 5: Update project progress docs and run repository CI gate**

1. Add a `[x]` entry documenting this fix with verifiable code paths and test commands in `docs/project-management/desktop.md`, and update the corresponding count in `docs/project-management/README.md`.
2. Run `cd yi-agent-rs && just ci-fast` (and `just ci` before merging to `main`).
3. Commit:
```bash
git add desktop/src/hooks/useThreadMutations.ts desktop/src/hooks/useThreadMutations.test.tsx desktop/src/App.tsx desktop/src/App.test.tsx docs/project-management/desktop.md docs/project-management/README.md
git commit -m "fix(desktop): preserve draft content when adding workspace via browse"
```
