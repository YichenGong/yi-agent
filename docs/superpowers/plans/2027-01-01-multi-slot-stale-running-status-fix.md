# Multi-Slot Stale Running Status Fix Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Fix the bug where a thread that finishes in an inactive slot (local/remote multi-slot) stays permanently stuck in `running` (`turnActive = true`) or misses new messages after switching back to that slot.

**Architecture:** Four coordinated fixes across the desktop frontend state pipeline: (1) trigger per-slot `refreshThreads(slot)` on all `thread/status/updated` transitions (not only `running`) before `ownsThreadView`, (2) clear `v.sleeping` when `ThreadStore.seed` overwrites status to `idle`, (3) re-seed `ThreadStore` from cached per-slot groups when `refreshThreads` hits `notModified` on the active slot, and (4) clear stale `warm` entries and `statusSource` locks via `store.forgetPushStatuses()` plus synchronous `store.seed()` from cached slot groups (and async `refreshThreads(slot)` fallback) in `useSlotSwitching` (`focusSlot` and `switchSlot`).

**Tech Stack:** TypeScript, React, Vitest (`desktop/`).

## Global Constraints

- Only modify frontend files and tests under `desktop/src/`; do not change server protocols or add new dependencies.
- Follow strict TDD for every task: write a failing test, confirm it fails for the expected reason, implement the minimal fix, confirm it passes, then commit.
- Verify with `cd desktop && npx vitest run` and `cd desktop && npx tsc --noEmit` before finishing.
- Commit messages must use conventional commits (<= 72 chars first line), without `Co-Authored-By: Claude ...`.

---

### Task 1: Trigger per-slot `refreshThreads` on all `thread/status/updated` notifications

**Files:**
- Modify: `desktop/src/hooks/notificationRouter.ts:451-465`
- Test: `desktop/src/hooks/notificationRouter.test.ts`

**Interfaces:**
- Consumes: `sess.refreshThreads(slot?: Slot)` in `desktop/src/hooks/notificationRouter.ts`
- Produces: Inactive-slot `thread/status/updated` (`idle` / `awaiting_approval` / `running`) always invokes `sess.refreshThreads(slot)` while still being blocked from `store.applyNotification` by `ownsThreadView`.

- [ ] **Step 1: Write the failing test**

In `desktop/src/hooks/notificationRouter.test.ts`, add tests verifying that an inactive slot receiving `thread/status/updated` with `status: "idle"` or `status: "awaiting_approval"` calls `sess.refreshThreads(slot)` without calling `store.applyNotification`:

```ts
  it("refreshes the inactive slot's thread list on thread/status/updated(idle) and awaiting_approval without writing to store", () => {
    const refreshThreads = vi.fn(async () => null);
    const applyNotification = vi.fn(() => true);
    const activeSlotRef = { current: "remote-1" as Slot };
    const { onNotification } = buildRouter({
      slot: LOCAL_SLOT,
      activeSlotRef,
      sess: { refreshThreads },
      store: { applyNotification },
    });

    onNotification({
      method: "thread/status/updated",
      params: { thread_id: "t-local", status: "idle" },
    });
    onNotification({
      method: "thread/status/updated",
      params: { thread_id: "t-local", status: "awaiting_approval" },
    });

    expect(refreshThreads).toHaveBeenCalledTimes(2);
    expect(refreshThreads).toHaveBeenNthCalledWith(1, LOCAL_SLOT);
    expect(refreshThreads).toHaveBeenNthCalledWith(2, LOCAL_SLOT);
    expect(applyNotification).not.toHaveBeenCalled();
  });
```

*(Adapt helper names like `buildRouter` / `createNotificationRouter` to match the existing test file's factory function.)*

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/notificationRouter.test.ts`
Expected: FAIL — `refreshThreads` is called 0 times for `idle` and `awaiting_approval`.

- [ ] **Step 3: Write minimal implementation**

In `desktop/src/hooks/notificationRouter.ts` around line 455, change:

```ts
        if (n.method === "thread/status/updated" && n.params.status === "running") {
          void sess.refreshThreads(slot);
        }
```

to:

```ts
        if (n.method === "thread/status/updated") {
          void sess.refreshThreads(slot);
        }
```

Update the adjacent comment to note that all status transitions (`running`, `awaiting_approval`, `idle`) refresh the source slot's list snapshot so inactive slots never stay stuck on a stale status.

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/hooks/notificationRouter.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/notificationRouter.ts desktop/src/hooks/notificationRouter.test.ts
git commit -m "fix(desktop): refresh source slot on all thread/status/updated transitions"
```

---

### Task 2: Clear `sleeping` in `ThreadStore.seed` when snapshot resets status to `idle`

**Files:**
- Modify: `desktop/src/lib/threadStore.ts:612-629`
- Test: `desktop/src/lib/threadStore.test.ts`

**Interfaces:**
- Consumes: `ThreadStore.forgetPushStatuses()`, `ThreadStore.seed(threads: ThreadSummary[])`
- Produces: Snapshot seeding to `"idle"` clears `v.sleeping = null` in addition to resetting `v.status` and `v.session.turnActive`.

- [ ] **Step 1: Write the failing test**

In `desktop/src/lib/threadStore.test.ts`, add a test confirming that after `turn/sleepStarted` sets `sleeping` and `forgetPushStatuses()` clears live status locks, seeding an `"idle"` snapshot clears `sleeping`:

```ts
  it("seed clears sleeping badge when snapshot transitions thread back to idle", () => {
    const store = new ThreadStore();
    store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "turn-1" },
    });
    store.applyNotification({
      method: "turn/sleepStarted",
      params: { threadId: "t1", seconds: 60, reason: "waiting" },
    });
    expect(store.peek("t1")?.sleeping).not.toBeNull();

    store.forgetPushStatuses();
    store.seed([
      {
        thread_id: "t1",
        cwd: "/tmp",
        model: "m",
        created_at: 1,
        updated_at: 2,
        status: "idle",
      },
    ]);

    expect(store.peek("t1")?.status).toBe("idle");
    expect(store.peek("t1")?.session.turnActive).toBe(false);
    expect(store.peek("t1")?.sleeping).toBeNull();
  });
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts`
Expected: FAIL — `store.peek("t1")?.sleeping` is still `{ seconds: 60, ... }`.

- [ ] **Step 3: Write minimal implementation**

In `desktop/src/lib/threadStore.ts` inside `seed(threads)` (lines 614–618):

```ts
        const fromSnapshot = this.statusSource.get(t.thread_id) !== "live";
        if (fromSnapshot) {
          v.status = t.status ?? "idle";
          this.statusSource.set(t.thread_id, "snapshot");
          if (v.status === "idle") {
            v.sleeping = null;
          }
        }
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts
git commit -m "fix(desktop): clear sleeping badge when ThreadStore.seed restores idle"
```

---

### Task 3: Seed `ThreadStore` from cached groups when `refreshThreads` hits `notModified` on the active slot

**Files:**
- Modify: `desktop/src/hooks/useSessionState.ts:525-535`
- Test: `desktop/src/hooks/useSessionState.test.tsx`

**Interfaces:**
- Consumes: `groupsBySlotRef.current[targetSlot]`, `resolveActiveSlot()`, `store.seed(...)`
- Produces: Active-slot `refreshThreads(slot)` always feeds `store.seed` even when the server responds with `{ notModified: true }`.

- [ ] **Step 1: Write the failing test**

In `desktop/src/hooks/useSessionState.test.tsx`, add a test covering:
1. A thread `"t1"` in `LOCAL_SLOT` has `status: "running"` (`statusSource = "live"`, `turnActive = true`) in `ThreadStore`.
2. Active slot changes to `"remote-1"`.
3. `refreshThreads(LOCAL_SLOT)` runs while inactive and receives `{ groups: [...t1 status "idle"...], pinned: [], etag: "etag-idle" }` — this caches `groupsBySlotRef.current[LOCAL_SLOT]` and `etag-idle`, without seeding `store`.
4. Active slot switches back to `LOCAL_SLOT`, `store.forgetPushStatuses()` is called, and `refreshThreads(LOCAL_SLOT)` runs again and receives `{ notModified: true }`.
5. Assert `store.peek("t1")?.status === "idle"` and `store.peek("t1")?.session.turnActive === false`.

```ts
  it("re-seeds ThreadStore from cached groups when refreshThreads hits notModified on active slot", async () => {
    let activeSlot: Slot = LOCAL_SLOT;
    const store = new ThreadStore();
    store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "turn-1" },
    });
    expect(store.peek("t1")?.status).toBe("running");

    let call = 0;
    const localClient = {
      request: vi.fn(async (method: string) => {
        if (method === "thread/listAll") {
          call += 1;
          if (call === 1) {
            return {
              groups: [
                {
                  workspace: "/ws",
                  exists: true,
                  threads: [
                    {
                      thread_id: "t1",
                      cwd: "/ws",
                      model: "m",
                      created_at: 1,
                      updated_at: 2,
                      status: "idle",
                    },
                  ],
                },
              ],
              pinned: [],
              etag: "etag-idle",
            };
          }
          return { notModified: true };
        }
        return {};
      }),
    } as unknown as RpcClient;

    const { result } = renderHook(() =>
      useSessionState({
        store,
        railStore: new SubagentRailStore(),
        clientRef: { current: localClient },
        clientForSlot: (slot) => (slot === LOCAL_SLOT ? localClient : null),
        activeSlot: () => activeSlot,
      }),
    );

    // Inactive refresh caches the idle snapshot + etag without seeding store.
    activeSlot = "remote-1";
    await act(async () => {
      await result.current.refreshThreads(LOCAL_SLOT);
    });
    expect(store.peek("t1")?.status).toBe("running");

    // Switching back clears push status locks; next refresh returns notModified.
    activeSlot = LOCAL_SLOT;
    store.forgetPushStatuses();
    await act(async () => {
      await result.current.refreshThreads(LOCAL_SLOT);
    });

    expect(store.peek("t1")?.status).toBe("idle");
    expect(store.peek("t1")?.session.turnActive).toBe(false);
  });
```

*(Adjust `useSessionState` option names to match the exact props used in `desktop/src/hooks/useSessionState.test.tsx`.)*

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/useSessionState.test.tsx`
Expected: FAIL — `store.peek("t1")?.status` remains `"running"`.

- [ ] **Step 3: Write minimal implementation**

In `desktop/src/hooks/useSessionState.ts` around lines 529–533, replace:

```ts
        if (r.notModified) {
          // 列表未变：内存里的 groups/pinned 已是权威值，跳过重播种与重写缓存，
          // 避免无意义的重渲染。返回值与全量响应一致，调用方无感。
          return groupsBySlotRef.current[targetSlot] ?? EMPTY_GROUPS;
        }
```

with:

```ts
        if (r.notModified) {
          // 列表未变：内存里的 groups/pinned 已是权威值，跳过重写缓存。
          // 若该槽位此刻是活动槽位，仍需把已缓存快照喂给 store.seed：它可能在非活动
          // 期间就已经拿到这份 ETag（当时未 seed），切回后靠此同步权威状态；对已有
          // `statusSource === "live"` 的条目 `seed` 内部有守卫，保持幂等。
          const cached = groupsBySlotRef.current[targetSlot] ?? EMPTY_GROUPS;
          if (targetSlot === resolveActiveSlot()) {
            store.seed(cached.flatMap((g) => g.threads));
          }
          return cached;
        }
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/hooks/useSessionState.test.tsx`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useSessionState.ts desktop/src/hooks/useSessionState.test.tsx
git commit -m "fix(desktop): seed ThreadStore on active-slot notModified refreshThreads"
```

---

### Task 4: Reset stale push statuses and `warm` set on slot switch (`focusSlot` & `switchSlot`) and wire `warm` in `App.tsx`

**Files:**
- Modify: `desktop/src/hooks/useSlotSwitching.ts:28-48, 228-355`
- Modify: `desktop/src/App.tsx:3461-3481`
- Test: `desktop/src/hooks/useSlotSwitching.test.tsx`

**Interfaces:**
- Consumes: `store.forgetPushStatuses()`, `store.seed(...)`, `sess.groupsBySlotRef`, `sess.refreshThreads(slot)`, `warm?: { current: Set<string> }`
- Produces: Both `focusSlot(slot)` and `switchSlot(target)` clear `warm`, call `store.forgetPushStatuses()`, synchronously seed `store` from `sess.groupsBySlotRef.current[slot]` when present, and trigger `sess.refreshThreads(slot)` as fallback.

- [ ] **Step 1: Write the failing tests**

In `desktop/src/hooks/useSlotSwitching.test.tsx`, add two tests covering both `focusSlot` and `switchSlot`:
1. `focusSlot` clears stale `"live"` running status and `warm` entries, synchronously seeds cached `"idle"` snapshot for the target slot before returning (so a synchronous `selectThreadBase` immediately sees `"idle"`), and triggers `refreshThreads(slot)`.
2. `switchSlot` clears stale `"live"` running status and `warm` entries so switching back to a slot whose thread finished while away resets `status` to `"idle"` and `turnActive` to `false`, while still popping any pending approval for the target slot after `forgetPushStatuses()`.

```ts
  it("focusSlot forgets stale live running status, clears warm, synchronously seeds cached slot groups, and refreshes", async () => {
    const store = new ThreadStore();
    const warm = { current: new Set<string>(["t1"]) };
    store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "turn-1" },
    });
    expect(store.peek("t1")?.status).toBe("running");
    expect(store.peek("t1")?.session.turnActive).toBe(true);

    // Setup hook with LOCAL_SLOT cached groups containing t1 with status: "idle",
    // starting activeSlot on "remote-1", and passing `warm`.
    // ...
    act(() => {
      result.current.focusSlot(LOCAL_SLOT);
    });

    // Synchronous check immediately after focusSlot (matches App.tsx calling selectThreadBase synchronously):
    expect(warm.current.has("t1")).toBe(false);
    expect(store.peek("t1")?.status).toBe("idle");
    expect(store.peek("t1")?.session.turnActive).toBe(false);
    expect(localClient.request).toHaveBeenCalledWith(
      "thread/listAll",
      expect.anything(),
    );
  });

  it("switchSlot forgets stale live running status and clears warm when returning to a slot whose turn finished", async () => {
    const store = new ThreadStore();
    const warm = { current: new Set<string>(["t1"]) };
    store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "turn-1" },
    });

    // Setup hook starting on "remote-1" where localClient's thread/listAll returns t1 with status: "idle".
    // ...
    await act(async () => {
      await result.current.switchSlot(LOCAL_SLOT);
    });

    expect(warm.current.has("t1")).toBe(false);
    expect(store.peek("t1")?.status).toBe("idle");
    expect(store.peek("t1")?.session.turnActive).toBe(false);
  });
```

*(Reuse the existing harness in `useSlotSwitching.test.tsx` to build `registry`, `sess`, and `useSlotSwitching` with `warm`.)*

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/hooks/useSlotSwitching.test.tsx`
Expected: FAIL — `warm.current.has("t1")` is still `true` and `store.peek("t1")?.status` is still `"running"`.

- [ ] **Step 3: Write minimal implementation**

In `desktop/src/hooks/useSlotSwitching.ts`:
1. Add `"groupsBySlotRef"` to `sess: Pick<ReturnType<typeof useSessionState>, ...>` and add `warm?: { current: Set<string> };` to `UseSlotSwitchingDeps`.
2. Destructure `warm` in `useSlotSwitching`.
3. Define a local helper `resetSlotViewState(target: Slot)` inside `useSlotSwitching` (or via `useCallback`):

```ts
  const resetSlotViewState = useCallback(
    (target: Slot): void => {
      // 正文 LRU、回收标记与热会话集合均只归属于当前活动槽位：切走期间
      // `ownsThreadView` 会拦截旧槽位内容帧，且不同槽位的 thread id 不保证全局唯一。
      residencyRef.current.clear();
      evictedTranscripts.current.clear();
      warm?.current.clear();
      // 清除跨槽位陈旧的 `"live"` 状态锁与旧槽位残留审批框，随后立刻用目标槽位
      // 已缓存的最新列表快照同步重播种，确保紧随 `focusSlot` 的同步 `selectThreadBase`
      // 立即看到权威状态（例如后台期间已完成的会话不再滞留 `running`）。
      store.forgetPushStatuses();
      const cachedGroups = sess.groupsBySlotRef.current[target];
      if (cachedGroups && cachedGroups.length > 0) {
        store.seed(cachedGroups.flatMap((g) => g.threads));
      }
    },
    [residencyRef, evictedTranscripts, warm, store, sess.groupsBySlotRef],
  );
```

4. In `focusSlot(slot)`:
   - Replace `residencyRef.current.clear(); evictedTranscripts.current.clear();` with `resetSlotViewState(slot);` (keeping it **before** `popPendingApproval(slot)`).
   - Add `void sess.refreshThreads(slot);` alongside `void probeRemoteNeedsModels(slot, run);` so any in-flight background transition is reconciled asynchronously.
5. In `switchSlot(target)`:
   - Replace `residencyRef.current.clear(); evictedTranscripts.current.clear();` (step 4) with `resetSlotViewState(target);` (before `popPendingApproval(target)`).

In `desktop/src/App.tsx` around line 3461, pass `warm: selectionLedger.warm` to `useSlotSwitching({ ... })`.

- [ ] **Step 4: Run tests and typecheck to verify everything passes**

Run:
```bash
cd desktop && npx vitest run src/hooks/useSlotSwitching.test.tsx && npx tsc --noEmit
```
Expected: PASS with 0 errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/hooks/useSlotSwitching.ts desktop/src/hooks/useSlotSwitching.test.tsx desktop/src/App.tsx
git commit -m "fix(desktop): reset live push statuses and warm set on slot switch"
```

---

### Task 5: Full Desktop Verification

**Files:**
- None (verification only)

- [ ] **Step 1: Run full desktop Vitest suite and TypeScript typecheck**

Run:
```bash
cd desktop && npx vitest run && npx tsc --noEmit
```
Expected: All test files pass, 0 TypeScript errors.

- [ ] **Step 2: Run repository fast CI check**

Run:
```bash
cd yi-agent-rs && just ci-fast
```
Expected: PASS.
