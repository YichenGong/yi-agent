# Mobile Pre-Warm and Delayed Preparing Notice Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Pre-warm cold remote threads silently when the user starts typing or picking images, and delay showing the `"运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送"` notice by 400ms during `send()`.

**Architecture:** All changes stay in the desktop/mobile React frontend (`desktop/src/lib/threadStore.ts`, `desktop/src/App.tsx`, and their unit/integration tests). `ThreadStore.resetAllRuntimeStates` clears stale `activationError` on reconnect; `App.tsx` adds a guarded `maybePrewarmRuntime(id)` invoked from `changeDraft` (non-empty text) and `pickImagesOnRemote` (non-empty picked files), and updates the `if (activating)` wait block in `send()` to schedule the preparing notice after `PREPARING_NOTICE_DELAY_MS = 400`.

**Tech Stack:** TypeScript, React, Vitest (`desktop/`).

## Global Constraints

- Only remote clients (`isRemoteClient() === true`) trigger background pre-warming; desktop local mode continues to activate on `selectThread`.
- Browsing or switching threads without typing/picking images must remain read-only (zero `thread/resume` calls).
- Delay threshold for showing the preparing notice is exactly `400` ms (`PREPARING_NOTICE_DELAY_MS = 400`).
- Existing preparing copy is preserved verbatim: `"运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送"`.
- Existing timeout copy is preserved verbatim: `"运行环境仍未就绪，本次发送已取消；草稿已保留，请稍后重新发送"`.
- Existing activation-failure copy is preserved verbatim: `` `运行环境未就绪：${activationError}；请重新选择此会话以重试` ``.
- Do not call `maybePrewarmRuntime` before `pickImageFiles()` in `pickImagesOnRemote` (iOS requires `input.click()` synchronously inside the user gesture task).

---

### Task 1: Clear `activationError` in `ThreadStore.resetAllRuntimeStates`

**Files:**
- Modify: `desktop/src/lib/threadStore.ts:478-480`
- Test: `desktop/src/lib/threadStore.test.ts:550-573`

**Interfaces:**
- Consumes: `ThreadStore.resetAllRuntimeStates(state: RuntimeState): void`
- Produces: `resetAllRuntimeStates` resets both `v.runtimeState = state` and `v.activationError = null` on every view so reconnect clears prior pre-warm failures.

- [ ] **Step 1: Write the failing test in `desktop/src/lib/threadStore.test.ts`**

Add a test inside the existing `resetAllRuntimeStates` suite right after line 572:

```ts
  it("resetAllRuntimeStates clears stale activationError on reconnect", () => {
    const s = new ThreadStore();
    const a = s.view("a");
    a.runtimeState = "cold";
    a.activationError = "激活超时";

    s.resetAllRuntimeStates("cold");

    expect(s.view("a").runtimeState).toBe("cold");
    expect(s.view("a").activationError).toBeNull();
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts`
Expected: FAIL — `expected '激活超时' to be null`.

- [ ] **Step 3: Implement the minimal change in `desktop/src/lib/threadStore.ts`**

Update `resetAllRuntimeStates`:

```ts
  resetAllRuntimeStates(state: RuntimeState): void {
    for (const v of this.views.values()) {
      v.runtimeState = state;
      v.activationError = null;
    }
  }
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts
git commit -m "fix(desktop): clear activationError when resetting runtime states on reconnect"
```

---

### Task 2: Silent background pre-warm on non-empty draft input and remote image picking

**Files:**
- Modify: `desktop/src/App.tsx:2695-2700` (add `maybePrewarmRuntime`), `desktop/src/App.tsx:4276-4290` (`pickImagesOnRemote`), `desktop/src/App.tsx:4369-4375` (`changeDraft`)
- Test: `desktop/src/App.test.tsx` (near line 10647, remote lazy-activation suite, and near line 5772, remote image upload suite)

**Interfaces:**
- Consumes: `isRemoteClient()`, `offline`, `listSyncedRef.current`, `clientRef.current`, `store.peek(id)`, `ensureRuntimeActive(id)` (from `desktop/src/App.tsx`), `resetAllRuntimeStates` (from Task 1).
- Produces: `maybePrewarmRuntime(id: string): void` in `App.tsx`, called by `changeDraft` when `text.trim().length > 0` and by `pickImagesOnRemote` when `files.length > 0`.

- [ ] **Step 1: Write failing tests in `desktop/src/App.test.tsx`**

Add tests in the remote lazy-activation `describe` block (around line 10675):

```ts
  it("silently pre-warms a cold remote thread on first non-empty draft without repeating on further keystrokes", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
    });
    state.dataSources["thread/resume"] = (params) => resumeOk((params as { threadId: string }).threadId);
    render(<App />);
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());
    expect(resumes()).toHaveLength(0);

    // 仅输入空白字符不触发预热。
    typeMobile("   ");
    expect(resumes()).toHaveLength(0);

    // 输入首个非空字符：后台发起一次轻量激活，不发 turn/start。
    typeMobile("h");
    await waitFor(() => expect(resumes()).toHaveLength(1));
    expect((resumes()[0].params as { skipHistory?: boolean }).skipHistory).toBe(true);
    expect(requests("turn/start")).toHaveLength(0);

    // 继续打字不重复触发。
    typeMobile("hello there");
    expect(resumes()).toHaveLength(1);

    // 发送直接走 turn/start，不再额外 resume。
    clickSend();
    await waitFor(() => expect(requests("turn/start").length).toBe(1));
    expect(resumes()).toHaveLength(1);
  });

  it("suppresses pre-warm error banner and retry storm while typing, then retries on send and after reconnect", async () => {
    asRemote();
    state.dataSources["thread/readItems"] = () => ({
      items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
    });
    let attempt = 0;
    state.dataSources["thread/resume"] = (params) => {
      attempt += 1;
      if (attempt === 1) throw { code: -32602, message: "prewarm boom" };
      return resumeOk((params as { threadId: string }).threadId);
    };
    render(<App />);
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());

    // 首次打字触发预热并失败：静默不弹错误，继续打字不再重发。
    typeMobile("h");
    await waitFor(() => expect(resumes()).toHaveLength(1));
    expect(document.body.textContent).not.toContain("prewarm boom");
    expect(document.body.textContent).not.toContain("运行环境未就绪");

    typeMobile("hello");
    typeMobile("hello world");
    expect(resumes()).toHaveLength(1);

    // 点发送会清掉旧错并重试激活，成功后发出。
    clickSend();
    await waitFor(() => expect(resumes()).toHaveLength(2));
    await waitFor(() => expect(requests("turn/start").length).toBe(1));

    // 断线重连后再次失败 -> 再重连 -> 打字可重新触发预热。
    attempt = 0;
    act(() => {
      for (const cb of state.statusHandlers) cb({ state: "exited", code: 1 });
    });
    await waitFor(() => expect(clients.length).toBe(2));
    await waitFor(() => expect(screen.getByText("tail message")).toBeTruthy());

    typeMobile("x");
    await waitFor(() =>
      expect(clients[1].requests.filter((r) => r.method === "thread/resume")).toHaveLength(1),
    );
  });
```

And add a test in the remote image upload `describe` block (around line 5810):

```ts
  it("silently pre-warms a cold remote thread as soon as images are picked before upload finishes", async () => {
    asRemote();
    let releaseUpload: (() => void) | null = null;
    state.dataSources["image/upload/begin"] = async () => {
      await new Promise<void>((resolve) => { releaseUpload = resolve; });
      return { uploadId: "u1", chunkSize: 1024 };
    };
    state.dataSources["image/upload/chunk"] = () => ({});
    state.dataSources["image/upload/commit"] = () => ({
      uploadId: "u1",
      path: ".yi-agent/uploads/u1.png",
    });
    state.dataSources["thread/resume"] = (params) => ({
      thread_id: (params as { threadId: string }).threadId,
      cwd: "/w",
      model: "m",
      permission_mode: "normal",
    });
    render(<App />);
    await waitForColdOpen();

    // 启动选图（上传会卡在 begin），预热必须已经发出。
    const picking = pickImagesRemote([
      new File([new Uint8Array([1, 2, 3])], "截图.png", { type: "image/png" }),
    ]);
    await waitFor(() =>
      expect(clients[0].requests.some((r) => r.method === "thread/resume")).toBe(true),
    );
    const resumeReq = clients[0].requests.find((r) => r.method === "thread/resume");
    expect((resumeReq?.params as { skipHistory?: boolean })?.skipHistory).toBe(true);

    releaseUpload?.();
    await picking;
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "silently pre-warms|suppresses pre-warm error"`
Expected: FAIL — `resumes()` is 0 on typing / before upload finishes.

- [ ] **Step 3: Implement `maybePrewarmRuntime` and wire it in `desktop/src/App.tsx`**

Right after `ensureRuntimeActiveRef.current = ensureRuntimeActive;` (around line 2697), add:

```ts
  /**
   * 后台静默预热冷态远端会话（仅在开始输入非空草稿或选图后调用）。
   *
   * 护栏：
   * - 仅远端在线且列表已对账时触发；
   * - 只针对 `runtimeState === "cold"` 且无上次失败记录（`activationError == null`）的会话，
   *   避免预热失败后在每次击键上形成重试风暴；
   * - 运行中/待审批或正文尚在加载/加载失败的会话不预热。
   */
  const maybePrewarmRuntime = (id: string): void => {
    if (!isRemoteClient()) return;
    if (offline || !listSyncedRef.current || !clientRef.current) return;
    const view = store.peek(id);
    if (!view) return;
    if (view.runtimeState !== "cold") return;
    if (view.activationError) return;
    if (view.status === "running" || view.status === "awaiting_approval") return;
    if (view.syncState === "syncing" || view.syncState === "failed") return;
    void ensureRuntimeActive(id);
  };
```

In `pickImagesOnRemote` (around line 4282), right after `if (files.length === 0) return;`:

```ts
    const files = await pickImageFiles();
    if (files.length === 0) return;
    maybePrewarmRuntime(id);
```

In `changeDraft` (around line 4369):

```ts
  const changeDraft = (text: string, id: string | null = store.currentId) => {
    if (!id) return;
    store.setDraft(id, text);
    if (text.trim().length > 0) {
      maybePrewarmRuntime(id);
    }
    force((v) => v + 1);
  };
```

- [ ] **Step 4: Run targeted tests and check existing lazy-activation tests**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "silently pre-warms|suppresses pre-warm error|activates the runtime lazily|keeps the draft when activation fails|resets runtimeState on reconnect|activates before /clear"`
Expected: PASS.

Note: Check whether `"keeps the draft when activation fails and retries with another skipHistory resume"` (line 10677) needs adjustment now that `typeMobile("keep my draft")` triggers pre-warm before `clickSend()`. If `typeMobile` consumes attempt 1 and fails silently, `clickSend()` will then consume attempt 2 and succeed! Inspect the test output carefully: if that existing test expects `clickSend()` to be attempt 1, either make attempts 1 and 2 fail (so attempt 1 is silent pre-warm failure and attempt 2 is first send failure, then second clickSend is attempt 3) or assert the new intended lifecycle explicitly without weakening coverage.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): silently pre-warm cold remote threads on typing and image pick"
```

---

### Task 3: Delay the "运行环境正在准备" notice by 400ms in `send()`

**Files:**
- Modify: `desktop/src/App.tsx:3984-4015`
- Test: `desktop/src/App.test.tsx:7862-7884` (update existing immediate assertion for 400ms delay) + new tests for delayed notice

**Interfaces:**
- Consumes: `pendingResumes`, `selectionRevision`, `store`, `sideSessionRef`, `SYNC_IDLE_TIMEOUT_MS` in `desktop/src/App.tsx`.
- Produces: exported constant `PREPARING_NOTICE_DELAY_MS = 400` in `desktop/src/App.tsx` and delayed notice logic in `send()`.

- [ ] **Step 1: Write failing tests in `desktop/src/App.test.tsx`**

Add tests covering all four 400ms branches (fast activation <400ms, slow activation >=400ms, cancel within 400ms, fail within 400ms):

```ts
  it("does not flash the preparing notice when activation finishes within 400ms", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      state.dataSources["thread/readItems"] = () => ({
        items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
      });
      let finishResume: ((v: unknown) => void) | null = null;
      state.dataSources["thread/resume"] = () =>
        new Promise((resolve) => { finishResume = resolve; });
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });
      expect(screen.getByText("tail message")).toBeTruthy();

      typeMobile("quick send");
      clickSend();
      await act(async () => { await vi.advanceTimersByTimeAsync(399); });
      expect(document.body.textContent).not.toContain("运行环境正在准备");

      await act(async () => {
        finishResume?.(resumeOk("t1"));
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(document.body.textContent).not.toContain("运行环境正在准备");
      expect(requests("turn/start")).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows the preparing notice after 400ms and clears it once activation completes", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      state.dataSources["thread/readItems"] = () => ({
        items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
      });
      let finishResume: ((v: unknown) => void) | null = null;
      state.dataSources["thread/resume"] = () =>
        new Promise((resolve) => { finishResume = resolve; });
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });

      typeMobile("slow send");
      clickSend();
      await act(async () => { await vi.advanceTimersByTimeAsync(399); });
      expect(document.body.textContent).not.toContain("运行环境正在准备");

      await act(async () => { await vi.advanceTimersByTimeAsync(1); });
      expect(document.body.textContent).toContain(
        "运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送",
      );

      await act(async () => {
        finishResume?.(resumeOk("t1"));
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(document.body.textContent).not.toContain("运行环境正在准备");
      expect(requests("turn/start")).toHaveLength(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("never shows the preparing notice if the user edits draft or switches thread within 400ms", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      state.dataSources["thread/readItems"] = () => ({
        items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
      });
      let finishResume: ((v: unknown) => void) | null = null;
      state.dataSources["thread/resume"] = () =>
        new Promise((resolve) => { finishResume = resolve; });
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });

      typeMobile("first draft");
      clickSend();
      await act(async () => { await vi.advanceTimersByTimeAsync(200); });
      typeMobile("edited draft");
      await act(async () => { await vi.advanceTimersByTimeAsync(300); });
      expect(document.body.textContent).not.toContain("运行环境正在准备");

      await act(async () => {
        finishResume?.(resumeOk("t1"));
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(requests("turn/start")).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });

  it("shows activation error instead of staying silent if activation fails within 400ms", async () => {
    vi.useFakeTimers();
    try {
      asRemote();
      state.dataSources["thread/readItems"] = () => ({
        items: [item("i-42", "tail message")], hasOlder: false, oldestItemId: "i-42",
      });
      let rejectResume: ((e: unknown) => void) | null = null;
      state.dataSources["thread/resume"] = () =>
        new Promise((_resolve, reject) => { rejectResume = reject; });
      render(<App />);
      await act(async () => { await vi.advanceTimersByTimeAsync(0); });

      typeMobile("will fail");
      clickSend();
      await act(async () => { await vi.advanceTimersByTimeAsync(100); });
      expect(document.body.textContent).not.toContain("运行环境正在准备");

      await act(async () => {
        rejectResume?.({ code: -1, message: "agent crashed" });
        await vi.advanceTimersByTimeAsync(0);
      });
      expect(document.body.textContent).not.toContain("运行环境正在准备");
      expect(document.body.textContent).toContain("运行环境未就绪：agent crashed");
      expect((document.querySelector("textarea") as HTMLTextAreaElement).value).toBe("will fail");
      expect(requests("turn/start")).toHaveLength(0);
    } finally {
      vi.useRealTimers();
    }
  });
```

- [ ] **Step 2: Run the new tests to verify they fail**

Run: `cd desktop && npx vitest run src/App.test.tsx -t "does not flash the preparing notice|shows the preparing notice after 400ms|never shows the preparing notice|shows activation error instead of staying silent"`
Expected: FAIL — preparing notice currently renders immediately at 0ms.

- [ ] **Step 3: Implement the 400ms delayed notice in `desktop/src/App.tsx`**

Export the constant near top-level constants in `desktop/src/App.tsx`:

```ts
export const PREPARING_NOTICE_DELAY_MS = 400;
```

Replace lines 3984–4014 in `send()` with:

```ts
    const activating = pendingResumes.current.get(id);
    if (activating) {
      const target = store.peek(id);
      const revision = selectionRevision.current;
      const submittedDraft = target?.draft;
      const preparing = "运行环境正在准备，完成后发送；切换会话或修改草稿将取消本次发送";
      const isStillWaiting = () =>
        clientRef.current === c &&
        selectionRevision.current === revision &&
        store.currentId === id &&
        store.peek(id) === target &&
        target?.draft === submittedDraft &&
        sideSessionRef.current.active === null;

      let noticeShown = false;
      const noticeTimer = window.setTimeout(() => {
        if (!isStillWaiting() || !pendingResumes.current.has(id)) return;
        if (target) {
          target.session.lastError = preparing;
          noticeShown = true;
          force((v) => v + 1);
        }
      }, PREPARING_NOTICE_DELAY_MS);

      let waitTimer: number | undefined;
      const activated = await Promise.race([
        activating.activation,
        new Promise<"timeout">((resolve) => {
          waitTimer = window.setTimeout(() => resolve("timeout"), SYNC_IDLE_TIMEOUT_MS);
        }),
      ]);
      window.clearTimeout(noticeTimer);
      window.clearTimeout(waitTimer);

      if (activated === "timeout") {
        if (
          store.peek(id) === target &&
          target &&
          (target.session.lastError === preparing || (!noticeShown && isStillWaiting()))
        ) {
          target.session.lastError = "运行环境仍未就绪，本次发送已取消；草稿已保留，请稍后重新发送";
          force((v) => v + 1);
        }
        return false;
      }
      if (noticeShown && target?.session.lastError === preparing) {
        target.session.lastError = null;
        force((v) => v + 1);
      }
      if (!activated) {
        if (isStillWaiting() && target?.activationError) {
          target.session.lastError = `运行环境未就绪：${target.activationError}；请重新选择此会话以重试`;
          force((v) => v + 1);
        }
        return false;
      }
      if (!isStillWaiting() || pendingResumes.current.has(id)) return false;
    }
```

- [ ] **Step 4: Update existing immediate-notice test at `desktop/src/App.test.tsx:7862`**

In `"desktop does not auto-send after navigating away and back during activation"` (lines 7862–7883), switch the test to `vi.useFakeTimers()` (or `await waitFor(..., { timeout: 1000 })`) so it advances past `400ms` before asserting `expect(document.body.textContent).toContain("运行环境正在准备")`, then navigates away and back and verifies no `turn/start` is sent.

- [ ] **Step 5: Run full desktop test suite and type check**

Run: `cd desktop && npx tsc --noEmit && npm test`
Expected: All tests pass, 0 TypeScript errors.

- [ ] **Step 6: Commit**

```bash
git add desktop/src/App.tsx desktop/src/App.test.tsx
git commit -m "feat(desktop): delay preparing notice by 400ms during runtime activation"
```

---

## Final Verification

- [ ] Run `cd desktop && npx tsc --noEmit && npm test` and verify 100% green.
- [ ] Run `cd yi-agent-rs && just fmt-check` (if any Rust files touched; none expected).
- [ ] Verify `git status` is clean.
