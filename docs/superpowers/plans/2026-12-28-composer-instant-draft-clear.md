# 主会话输入框回车即时清空 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Eliminate the <1s visual lag where submitted text lingers in the main session composer after the optimistic user bubble has already appeared, while preserving lossless draft/link/attachment recovery on send failure.

**Architecture:** Move draft, inline-link, and pending-attachment clearing in `useComposerActions.send` into the same `store.batch` as the optimistic `addUserMessage` call (and prior to `listModels`/`newThread` in draft-thread mode). Add guarded failure rollback that restores the submitted draft/links/attachments only when the user has not started typing new content or adding new attachments while the RPC was in flight. Sync `MessageInput` local editing sub-state (`undoRef`, `linkPopover`, `hoveredLinkId`) when controlled `value` transitions to empty.

**Tech Stack:** TypeScript, React 18, Vitest, Testing Library (`desktop/`).

## Global Constraints

- Scope is limited to the main session composer (`useComposerActions.ts` and `MessageInput.tsx`); do NOT alter side-session (`useSideSession.ts`), subagent (`TraceComposer.tsx`), slash command (`onSlashCommand`), or backend RPC code.
- Pre-send guards (offline, connecting, `syncing`, `failed`, cold-runtime activation wait, attachment while running, cancelled draft cwd picker) MUST NOT clear the draft or cause any flicker.
- Failure rollback MUST NOT overwrite new text, links, or attachments entered by the user while the request was in flight.
- Preserve existing `MessageInput` standalone prop contract (`onSend` returning `true`/`false` in unit tests where parent does not mutate store).
- Run `cd desktop && npm test` and verify all affected tests pass; commit in worktree using conventional commits without `Co-Authored-By`.

---

### Task 1: Main session optimistic draft/link/attachment clear with guarded failure rollback

**Files:**
- Modify: `desktop/src/hooks/useComposerActions.ts:806-953`
- Test: `desktop/src/hooks/useComposerActions.test.tsx`

**Interfaces:**
- Consumes: `ThreadStore.batch`, `ThreadStore.mutateSession`, `ThreadStore.setDraftState`, `ThreadStore.peek`, `setPending`
- Produces: Internal helper options parameter on `send` (or internal `sendIntoThread` helper) supporting `restoreDraftOnFailure?: boolean` for Task 2's draft-thread handoff:
  ```ts
  type SendInternalOpts = {
    restoreDraftOnFailure?: boolean;
  };
  ```

- [ ] **Step 1: Write failing tests for instant clear while RPC is in flight, failure rollback, and non-overwrite of new input**

Add a `describe("useComposerActions optimistic draft clearing", ...)` block to `desktop/src/hooks/useComposerActions.test.tsx`:

```tsx
describe("useComposerActions optimistic draft clearing", () => {
  const draftLink = {
    id: "l1",
    start: 3,
    end: 6,
    label: "文档",
    url: "https://example.com/docs",
  };

  it("clears draft, draftLinks, and pending attachments synchronously before turn/start resolves", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
    const file: PendingAttachment = {
      path: "/tmp/a.txt",
      name: "a.txt",
      size: 12,
      kind: "document",
    };
    let pendingState: Record<string, PendingAttachment[]> = { t1: [file] };
    const setPending = vi.fn(
      (updater: (prev: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>) => {
        pendingState = updater(pendingState);
      },
    );
    let resolveRpc!: (v: unknown) => void;
    const deps = makeDeps({ store, pending: pendingState, setPending });
    requestSpy(deps).mockImplementationOnce(
      () => new Promise((resolve) => { resolveRpc = resolve; }),
    );
    const { result } = renderHook(() => useComposerActions(deps));

    let sendPromise!: Promise<boolean>;
    act(() => {
      sendPromise = result.current.send("请看 @文档 吧");
    });

    // Before RPC resolves: bubble is present AND draft/links/attachments are already cleared.
    const view = store.peek("t1")!;
    expect(view.session.items.some((i) => i.type === "userMessage")).toBe(true);
    expect(view.draft).toBe("");
    expect(view.draftLinks).toEqual([]);
    expect(pendingState.t1).toEqual([]);

    await act(async () => {
      resolveRpc({});
      const ok = await sendPromise;
      expect(ok).toBe(true);
    });
    expect(store.peek("t1")?.draft).toBe("");
  });

  it("restores draft, draftLinks, and pending attachments when turn/start fails and draft is still empty", async () => {
    const store = new ThreadStore();
    seedIdle(store);
    store.setDraftState("t1", "请看 @文档 吧", [draftLink]);
    const file: PendingAttachment = {
      path: "/tmp/a.txt",
      name: "a.txt",
      size: 12,
      kind: "document",
    };
    let pendingState: Record<string, PendingAttachment[]> = { t1: [file] };
    const setPending = vi.fn(
      (updater: (prev: Record<string, PendingAttachment[]>) => Record<string, PendingAttachment[]>) => {
        pendingState = updater(pendingState);
      },
    );
    let rejectRpc!: (e: unknown) => void;
    const deps = makeDeps({ store, pending: pendingState, setPending });
    requestSpy(deps).mockImplementationOnce(
      () => new Promise((_, reject) => { rejectRpc = reject; }),
    );
    const { result } = renderHook(() => useComposerActions(deps));

    let sendPromise!: Promise<boolean>;
    act(() => {
      sendPromise = result.current.send("请看 @文档 吧");
    });

    expect(store.peek("t1")?.draft).toBe("");
    expect(pendingState.t1).toEqual([]);

    await act(async () => {
      rejectRpc({ code: -32000, message: "boom" });
      const ok = await sendPromise;
      expect(ok).toBe(false);
    });

    expect(store.peek("t1")?.session.items.some((i) => i.type === "userMessage")).toBe(false);
    expect(store.peek("t1")?.draft).toBe("请看 @文档 吧");
    expect(store.peek("t1")?.draftLinks).toEqual([draftLink]);
    expect(pendingState.t1).toEqual([file]);
  });

  it("does not overwrite new draft typed while turn/start is in flight on success or failure", async () => {
    // Success case
    const storeOk = new ThreadStore();
    seedIdle(storeOk);
    storeOk.setDraft("t1", "first");
    let resolveRpc!: (v: unknown) => void;
    const depsOk = makeDeps({ store: storeOk });
    requestSpy(depsOk).mockImplementationOnce(
      () => new Promise((resolve) => { resolveRpc = resolve; }),
    );
    const { result: resOk } = renderHook(() => useComposerActions(depsOk));

    let pOk!: Promise<boolean>;
    act(() => {
      pOk = resOk.current.send("first");
    });
    expect(storeOk.peek("t1")?.draft).toBe("");
    act(() => {
      storeOk.setDraft("t1", "second");
    });
    await act(async () => {
      resolveRpc({});
      await pOk;
    });
    expect(storeOk.peek("t1")?.draft).toBe("second");

    // Failure case
    const storeErr = new ThreadStore();
    seedIdle(storeErr);
    storeErr.setDraft("t1", "first");
    let rejectRpc!: (e: unknown) => void;
    const depsErr = makeDeps({ store: storeErr });
    requestSpy(depsErr).mockImplementationOnce(
      () => new Promise((_, reject) => { rejectRpc = reject; }),
    );
    const { result: resErr } = renderHook(() => useComposerActions(depsErr));

    let pErr!: Promise<boolean>;
    act(() => {
      pErr = resErr.current.send("first");
    });
    expect(storeErr.peek("t1")?.draft).toBe("");
    act(() => {
      storeErr.setDraft("t1", "second");
    });
    await act(async () => {
      rejectRpc({ code: -32000, message: "boom" });
      await pErr;
    });
    expect(storeErr.peek("t1")?.session.items.some((i) => i.type === "userMessage")).toBe(false);
    expect(storeErr.peek("t1")?.draft).toBe("second");
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/useComposerActions.test.tsx -t "optimistic draft clearing"`
Expected: FAIL — `store.peek("t1")?.draft` is still `"请看 @文档 吧"` / `"first"` while RPC is pending.

- [ ] **Step 3: Implement batched optimistic clear and guarded rollback in `useComposerActions.ts`**

In `desktop/src/hooks/useComposerActions.ts`:
1. Add an optional 5th internal parameter or helper options argument to `send` (keep public `ComposerActions["send"]` signature unchanged; wrap or accept internal `opts?: { restoreDraftOnFailure?: boolean }` on the internal function `sendInner` and expose `send` delegating to it).
2. Right before `store.mutateSession(id, ...)` around line 824:
   ```ts
   const links = draftLinks ?? store.peek(id)?.draftLinks ?? [];
   const wireLinks = draftLinksToWire(text, links);
   const optimisticClearDraft = store.peek(id)?.draft === text;
   const shouldRestoreDraft = optimisticClearDraft || Boolean(opts?.restoreDraftOnFailure);
   const optimisticClearPending = attachmentsOverride === undefined && files.length > 0;
   const shouldRestorePending = optimisticClearPending || (Boolean(opts?.restoreDraftOnFailure) && files.length > 0);

   store.batch(() => {
     store.mutateSession(id, (sess2) => {
       sess2.addUserMessage(
         text,
         documents.map((f) => ({ name: f.name, path: f.path, size: f.size })),
         wireLinks,
       );
     });
     if (optimisticClearDraft) {
       store.setDraftState(id, "", []);
     }
   });
   if (optimisticClearPending) {
     setPending((prev) => (prev[id]?.length ? { ...prev, [id]: [] } : prev));
   }

   const rollbackOptimistic = () => {
     store.batch(() => {
       store.mutateSession(id, (sess2) => {
         sess2.dropLocalUserMessage(text);
       });
       if (shouldRestoreDraft) {
         const cur = store.peek(id);
         if (cur && cur.draft === "" && cur.draftLinks.length === 0) {
           store.setDraftState(id, text, links);
         }
       }
     });
     if (shouldRestorePending) {
       setPending((prev) =>
         (prev[id]?.length ?? 0) === 0 ? { ...prev, [id]: files } : prev,
       );
     }
   };
   ```
3. In the RPC success branch (lines 888-896): remove the post-await `setPending(...)` and `if (store.peek(id)?.draft === text) store.setDraftState(id, "", [])` calls because they already ran synchronously before the RPC. Keep `void sess.refreshThreads(); return true;`.
4. In the `stale_context` catch branch (around lines 921-925) and the final error path (around lines 949-952): replace the bare `store.mutateSession(id, (sess2) => { sess2.dropLocalUserMessage(text); })` with `rollbackOptimistic()`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/hooks/useComposerActions.test.tsx`
Expected: PASS (all existing + new tests green).

- [ ] **Step 5: Commit Task 1**

```bash
git add desktop/src/hooks/useComposerActions.ts desktop/src/hooks/useComposerActions.test.tsx
git commit -m "fix(desktop): clear main composer draft synchronously with optimistic bubble"
```

---

### Task 2: Draft-thread (home new-session) instant clear and failure recovery

**Files:**
- Modify: `desktop/src/hooks/useComposerActions.ts:629-689`
- Test: `desktop/src/hooks/useComposerActions.test.tsx`

**Interfaces:**
- Consumes: `sendInner(..., { restoreDraftOnFailure: true })` from Task 1, `updateDraft`, `clearDraft`, `setPending`
- Produces: Instant draft-mode input clear after cwd is resolved, with conditional restore on `newThread` failure or downstream `turn/start` failure.

- [ ] **Step 1: Write failing tests for draft-thread instant clear and failure recovery**

Add tests in `desktop/src/hooks/useComposerActions.test.tsx`:

```tsx
describe("useComposerActions draft-thread optimistic clearing", () => {
  it("clears draft text and __draft__ attachments before listModels/newThread resolves", async () => {
    const store = new ThreadStore();
    store.clearSelection();
    let draftState: DraftThread = {
      cwd: "/repo",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: "hello draft",
      links: [],
    };
    const file: PendingAttachment = {
      path: "/tmp/doc.md",
      name: "doc.md",
      size: 10,
      kind: "document",
    };
    let pendingState: Record<string, PendingAttachment[]> = {
      [DRAFT_ATTACHMENT_KEY]: [file],
    };
    let resolveNewThread!: (id: string | null) => void;
    const deps = makeDeps({
      store,
      pending: pendingState,
      setPending: vi.fn((updater) => {
        pendingState = updater(pendingState);
      }),
      draftThread: draftState,
      updateDraft: vi.fn((updater) => {
        draftState = updater(draftState);
      }),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError: vi.fn(),
      newThread: vi.fn(() => new Promise<string | null>((r) => { resolveNewThread = r; })),
    });
    requestSpy(deps).mockResolvedValueOnce({ models: [] }).mockResolvedValueOnce({});
    const { result } = renderHook(() => useComposerActions(deps));

    let p!: Promise<boolean>;
    act(() => {
      p = result.current.send("hello draft");
    });

    // Cleared synchronously before newThread resolves
    expect(draftState.text).toBe("");
    expect(draftState.links).toEqual([]);
    expect(pendingState[DRAFT_ATTACHMENT_KEY]).toEqual([]);

    await act(async () => {
      resolveNewThread("t-new");
      expect(await p).toBe(true);
    });
  });

  it("restores draft text and __draft__ attachments when newThread returns null", async () => {
    const store = new ThreadStore();
    store.clearSelection();
    let draftState: DraftThread = {
      cwd: "/repo",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: "keep draft",
      links: [],
    };
    const file: PendingAttachment = {
      path: "/tmp/doc.md",
      name: "doc.md",
      size: 10,
      kind: "document",
    };
    let pendingState: Record<string, PendingAttachment[]> = {
      [DRAFT_ATTACHMENT_KEY]: [file],
    };
    const deps = makeDeps({
      store,
      pending: pendingState,
      setPending: vi.fn((updater) => {
        pendingState = updater(pendingState);
      }),
      draftThread: draftState,
      updateDraft: vi.fn((updater) => {
        draftState = updater(draftState);
      }),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError: vi.fn(),
      newThread: vi.fn(async () => null),
    });
    requestSpy(deps).mockResolvedValueOnce({ models: [] });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      expect(await result.current.send("keep draft")).toBe(false);
    });

    expect(draftState.text).toBe("keep draft");
    expect(pendingState[DRAFT_ATTACHMENT_KEY]).toEqual([file]);
  });

  it("restores text and attachments to the newly created thread if turn/start fails", async () => {
    const store = new ThreadStore();
    store.clearSelection();
    let draftState: DraftThread = {
      cwd: "/repo",
      mode: "normal",
      modelRef: null,
      reasoningEffort: null,
      text: "first turn",
      links: [],
    };
    const file: PendingAttachment = {
      path: "/tmp/doc.md",
      name: "doc.md",
      size: 10,
      kind: "document",
    };
    let pendingState: Record<string, PendingAttachment[]> = {
      [DRAFT_ATTACHMENT_KEY]: [file],
    };
    const deps = makeDeps({
      store,
      pending: pendingState,
      setPending: vi.fn((updater) => {
        pendingState = updater(pendingState);
      }),
      draftThread: draftState,
      updateDraft: vi.fn((updater) => {
        draftState = updater(draftState);
      }),
      persistNewThreadDefaults: vi.fn(),
      clearDraft: vi.fn(),
      setDraftError: vi.fn(),
      newThread: vi.fn(async () => "t-new"),
    });
    requestSpy(deps)
      .mockResolvedValueOnce({ models: [] })
      .mockRejectedValueOnce({ code: -32000, message: "failed" });
    const { result } = renderHook(() => useComposerActions(deps));

    await act(async () => {
      expect(await result.current.send("first turn")).toBe(false);
    });

    expect(store.peek("t-new")?.draft).toBe("first turn");
    expect(pendingState["t-new"]).toEqual([file]);
  });
});
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/hooks/useComposerActions.test.tsx -t "draft-thread optimistic clearing"`
Expected: FAIL — `draftState.text` is still `"hello draft"` before `newThread` resolves.

- [ ] **Step 3: Update draft-thread branch in `useComposerActions.ts`**

In `desktop/src/hooks/useComposerActions.ts` (lines 640-689):
1. After `cwd` is resolved (line 646) and before `await listModels(...)`:
   ```ts
   const submittedLinks = draftLinks ?? draftThread.links;
   const optimisticClearDraftText = draftThread.text === text;
   const optimisticClearDraftFiles = attachmentsOverride === undefined && files.length > 0;
   if (optimisticClearDraftText) {
     updateDraft?.((d) => ({ ...d, cwd, text: "", links: [] }));
   } else {
     updateDraft?.((d) => ({ ...d, cwd }));
   }
   if (optimisticClearDraftFiles) {
     setPending((prev) =>
       prev[DRAFT_ATTACHMENT_KEY]?.length
         ? { ...prev, [DRAFT_ATTACHMENT_KEY]: [] }
         : prev,
     );
   }
   ```
2. Keep `listModels` validation, `updateDraft?.((d) => ({ ...d, cwd, modelRef, reasoningEffort }))`, `persistNewThreadDefaults?.(...)`, and `const newId = await newThread(...)`.
3. If `!newId`:
   ```ts
   if (!newId) {
     if (optimisticClearDraftText) {
       updateDraft?.((d) =>
         d.text === "" && d.links.length === 0
           ? { ...d, cwd, modelRef, reasoningEffort, text, links: submittedLinks }
           : { ...d, cwd, modelRef, reasoningEffort },
       );
     }
     if (optimisticClearDraftFiles) {
       setPending((prev) =>
         (prev[DRAFT_ATTACHMENT_KEY]?.length ?? 0) === 0
           ? { ...prev, [DRAFT_ATTACHMENT_KEY]: files }
           : prev,
       );
     }
     return false;
   }
   ```
4. If `newId` succeeded:
   ```ts
   clearDraft?.();
   return sendInner(text, newId, submittedLinks, files, {
     restoreDraftOnFailure: true,
   });
   ```
   Do NOT pre-populate `store.setDraftState(newId, text, submittedLinks)` or `pending[newId] = files` before `sendInner`, so the new thread composer never flashes the already-submitted text or attachments.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/hooks/useComposerActions.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit Task 2**

```bash
git add desktop/src/hooks/useComposerActions.ts desktop/src/hooks/useComposerActions.test.tsx
git commit -m "fix(desktop): clear draft-thread composer immediately on submit"
```

---

### Task 3: Reset `MessageInput` local editing sub-state when parent clears `value`

**Files:**
- Modify: `desktop/src/components/MessageInput.tsx:730-750`
- Test: `desktop/src/components/MessageInput.test.tsx`

**Interfaces:**
- Consumes: `MessageInput` controlled props `value`, `draftLinks`, `onSend`
- Produces: Automatic reset of `undoRef`, `linkPopover`, `hoveredLinkId` whenever controlled `value` becomes `""` with no links, while keeping `clearSubmittedDraft` fallback intact for standalone callers.

- [ ] **Step 1: Write failing test in `MessageInput.test.tsx`**

Add a test in `desktop/src/components/MessageInput.test.tsx`:

```tsx
it("resets undo history and link popover when parent clears value synchronously on send", async () => {
  let resolveSend!: (ok: boolean) => void;
  function Harness() {
    const [val, setVal] = useState("hello");
    const onSend = vi.fn(() => {
      // Simulate useComposerActions.send clearing controlled value synchronously
      setVal("");
      return new Promise<boolean>((resolve) => {
        resolveSend = resolve;
      });
    });
    return (
      <MessageInput
        turnActive={false}
        onSend={onSend}
        onInterrupt={vi.fn()}
        mode="normal"
        onModeChange={vi.fn()}
        onSlashCommand={vi.fn()}
        value={val}
        onDraftChange={setVal}
        draftLinks={[]}
        onDraftStateChange={(next) => setVal(next)}
        attachments={[]}
        onPickAttachments={vi.fn()}
        onRemoveAttachment={vi.fn()}
        call={vi.fn(async () => ({}))}
      />
    );
  }
  render(<Harness />);
  const textarea = screen.getByRole("textbox") as HTMLTextAreaElement;
  fireEvent.change(textarea, { target: { value: "hello world" } });
  fireEvent.keyDown(textarea, { key: "Enter" });

  // Immediately empty before onSend resolves
  expect(textarea.value).toBe("");

  // Cmd+Z must not undo the already-submitted text back into the composer
  fireEvent.keyDown(textarea, { key: "z", metaKey: true });
  expect(textarea.value).toBe("");

  // Typing while in flight must survive when onSend resolves
  fireEvent.change(textarea, { target: { value: "next msg" } });
  await act(async () => {
    resolveSend(true);
  });
  expect(textarea.value).toBe("next msg");
});
```

- [ ] **Step 2: Run the new test to verify it fails**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx -t "resets undo history"`
Expected: FAIL — `Cmd+Z` restores `"hello"` / `"hello world"` because `undoRef` was not reset when parent cleared `value` to `""`.

- [ ] **Step 3: Reset local editing sub-state in `MessageInput.tsx` when `value === ""` and `links.length === 0`**

In `desktop/src/components/MessageInput.tsx`, right after the `useEffect` on `[threadId]` (around line 730), add:

```tsx
  // When the parent clears the controlled draft (e.g. optimistic clear on send),
  // drop stale undo history and link popover/hover state so Cmd+Z cannot resurrect
  // already-submitted text.
  useEffect(() => {
    if (value === "" && links.length === 0) {
      setLinkPopover(null);
      setHoveredLinkId(null);
      undoRef.current.reset();
    }
  }, [value, links.length]);
```

- [ ] **Step 4: Run full desktop test suite to verify no regressions**

Run: `cd desktop && npx vitest run src/components/MessageInput.test.tsx src/hooks/useComposerActions.test.tsx`
Expected: PASS.

Run: `cd desktop && npm test`
Expected: All desktop Vitest tests pass.

- [ ] **Step 5: Commit Task 3**

```bash
git add desktop/src/components/MessageInput.tsx desktop/src/components/MessageInput.test.tsx
git commit -m "fix(desktop): reset MessageInput undo and popover state on parent draft clear"
```
