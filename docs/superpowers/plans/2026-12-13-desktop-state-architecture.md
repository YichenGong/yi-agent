# Desktop 前端核心状态架构重构 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 在零新增运行时依赖的前提下，为 `desktop/src/` 建立基于 React 19 原生 `useSyncExternalStore` + `React.Context` 的四层状态架构，彻底消除全部 117 处 `force()`、治理 `SettingsDialog` / `ThreadSidebar` 的 prop drilling，并将 `App.tsx` 从 6,611 行瘦身到 < 3,000 行。

**Architecture:**
- Layer 1：为 `ThreadStore` 与 `SubagentRailStore` 加入全局/单会话版本号、订阅器、`batch()` 事务合并与显式写方法，并提供 `useThreadStore.ts`（`useSyncExternalStore` 桥接 hooks）。
- Layer 2：引入 `AppServicesContext`（RPC/宿主代理 + store/registry 稳定引用）与 `WorkspaceActionsContext`（侧栏/工作区动作回调稳定引用），保留组件可选 prop 覆盖以零破坏兼容单测。
- Layer 3：从 `App.tsx` 抽离 `useThreadSelection`、`useThreadMutations`、`useComposerActions` 三个领域编排 hooks，清理仅用于破循环的转发 ref，同时从 5 个既有 hooks 中彻底移除 `force` 参数。
- Layer 4：`App.tsx` 收敛为顶层布局组装、Provider 装配与主连接生命周期容器。

**Tech Stack:** React 19.1.0 (`useSyncExternalStore`, `createContext`, `useContext`), TypeScript 6, Vite 8, Vitest 3.2.7, `@testing-library/react` 16.3.3。

**Spec:** `docs/superpowers/specs/2026-12-13-desktop-state-architecture-design.md`

---

## 全局约定与基线验证

- 所有命令默认在 `desktop/` 目录运行（`npm test` 跑 Vitest，`npm run build` 跑 `tsc && vite build`）。
- 禁止修改 `desktop/package.json` 的 `dependencies`（零新增运行时依赖）。
- 禁止修改 `desktop/src/App.test.tsx` 的既有断言语义（除非确认为内部签名变更导致的类型错误，且必须保持行为断言等价）。
- 每个 Task 结束后独立 commit，遵循 conventional commits。

---

### Task 1: 为 `ThreadStore` 增加订阅、版本号与 `batch()` 机制

**Interfaces:**
- Consumes: `desktop/src/lib/threadStore.ts` 既有 `ThreadStore` 类与 `ThreadView` 接口。
- Produces: `ThreadStore` 新增 `subscribe`, `subscribeThread`, `getVersion`, `getThreadVersion`, `batch` 方法，所有既有写方法自动触发通知。

**Files:**
- Modify: `desktop/src/lib/threadStore.ts`
- Modify: `desktop/src/lib/threadStore.test.ts`（若不存在则创建）

- [ ] **Step 1: 确认 `threadStore.test.ts` 是否存在并先写失败测试**

在 `desktop/src/lib/threadStore.test.ts` 末尾追加（或新建文件）订阅、单 thread 订阅、取消订阅、`batch` 合并与嵌套 `batch` 的单测：

```ts
import { describe, expect, it, vi } from "vitest";
import { ThreadStore } from "./threadStore";

describe("ThreadStore reactivity", () => {
  it("increments global and per-thread versions on mutations", () => {
    const store = new ThreadStore();
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    const t2Spy = vi.fn();

    const unsubGlobal = store.subscribe(globalSpy);
    const unsubT1 = store.subscribeThread("t1", t1Spy);
    const unsubT2 = store.subscribeThread("t2", t2Spy);

    const v0 = store.getVersion();
    const t1v0 = store.getThreadVersion("t1");

    store.setDraft("t1", "hello");
    expect(store.getVersion()).toBe(v0 + 1);
    expect(store.getThreadVersion("t1")).toBe(t1v0 + 1);
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(1);
    expect(t2Spy).toHaveBeenCalledTimes(0);

    unsubGlobal();
    unsubT1();
    unsubT2();
    store.setDraft("t1", "world");
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(1);
  });

  it("coalesces notifications inside nested batch()", () => {
    const store = new ThreadStore();
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    store.subscribe(globalSpy);
    store.subscribeThread("t1", t1Spy);

    const ret = store.batch(() => {
      store.setDraft("t1", "a");
      store.batch(() => {
        store.setDraft("t1", "b");
        store.setDraft("t2", "c");
      });
      expect(globalSpy).toHaveBeenCalledTimes(0);
      expect(t1Spy).toHaveBeenCalledTimes(0);
      return 42;
    });

    expect(ret).toBe(42);
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(1);
  });

  it("notifies global and thread listeners on select, seed, drop, reset", () => {
    const store = new ThreadStore();
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    store.subscribe(globalSpy);
    store.subscribeThread("t1", t1Spy);

    store.seed([
      {
        thread_id: "t1",
        cwd: "/tmp",
        model: "m",
        title: "T1",
        created_at: 1,
        updated_at: 1,
        status: "idle",
      } as never,
    ]);
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(1);

    store.select("t1");
    expect(globalSpy).toHaveBeenCalledTimes(2);
    expect(t1Spy).toHaveBeenCalledTimes(2);

    store.drop("t1");
    expect(globalSpy).toHaveBeenCalledTimes(3);
    expect(t1Spy).toHaveBeenCalledTimes(3);

    store.reset();
    expect(globalSpy).toHaveBeenCalledTimes(4);
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts`
Expected: FAIL（`store.subscribe is not a function`）。

- [ ] **Step 3: 在 `desktop/src/lib/threadStore.ts` 实现订阅、版本号与 `batch()`**

在 `ThreadStore` 类中新增私有字段与方法：

```ts
  private version = 0;
  private threadVersions = new Map<string, number>();
  private listeners = new Set<() => void>();
  private threadListeners = new Map<string, Set<() => void>>();
  private batchDepth = 0;
  private pendingGlobalNotify = false;
  private pendingThreadNotifies = new Set<string>();
  private pendingAllThreadsNotify = false;

  subscribe(listener: () => void): () => void {
    this.listeners.add(listener);
    return () => {
      this.listeners.delete(listener);
    };
  }

  subscribeThread(id: string, listener: () => void): () => void {
    let set = this.threadListeners.get(id);
    if (!set) {
      set = new Set();
      this.threadListeners.set(id, set);
    }
    set.add(listener);
    return () => {
      const cur = this.threadListeners.get(id);
      if (!cur) return;
      cur.delete(listener);
      if (cur.size === 0) this.threadListeners.delete(id);
    };
  }

  getVersion(): number {
    return this.version;
  }

  getThreadVersion(id: string): number {
    return this.threadVersions.get(id) ?? 0;
  }

  batch<T>(fn: () => T): T {
    this.batchDepth += 1;
    try {
      return fn();
    } finally {
      this.batchDepth -= 1;
      if (this.batchDepth === 0) {
        this.flushNotifications();
      }
    }
  }

  private emit(threadId?: string): void {
    if (this.batchDepth > 0) {
      this.pendingGlobalNotify = true;
      if (threadId !== undefined) {
        this.pendingThreadNotifies.add(threadId);
      } else {
        this.pendingAllThreadsNotify = true;
      }
      return;
    }
    this.version += 1;
    if (threadId !== undefined) {
      this.threadVersions.set(threadId, (this.threadVersions.get(threadId) ?? 0) + 1);
      const set = this.threadListeners.get(threadId);
      if (set) {
        for (const fn of [...set]) fn();
      }
    } else {
      for (const id of this.threadListeners.keys()) {
        this.threadVersions.set(id, (this.threadVersions.get(id) ?? 0) + 1);
      }
      for (const set of [...this.threadListeners.values()]) {
        for (const fn of [...set]) fn();
      }
    }
    for (const fn of [...this.listeners]) fn();
  }

  private flushNotifications(): void {
    if (!this.pendingGlobalNotify) return;
    const notifyAll = this.pendingAllThreadsNotify;
    const ids = [...this.pendingThreadNotifies];
    this.pendingGlobalNotify = false;
    this.pendingAllThreadsNotify = false;
    this.pendingThreadNotifies.clear();

    this.version += 1;
    if (notifyAll) {
      for (const id of this.threadListeners.keys()) {
        this.threadVersions.set(id, (this.threadVersions.get(id) ?? 0) + 1);
      }
      for (const set of [...this.threadListeners.values()]) {
        for (const fn of [...set]) fn();
      }
    } else {
      for (const id of ids) {
        this.threadVersions.set(id, (this.threadVersions.get(id) ?? 0) + 1);
        const set = this.threadListeners.get(id);
        if (set) {
          for (const fn of [...set]) fn();
        }
      }
    }
    for (const fn of [...this.listeners]) fn();
  }
```

并在所有既有写方法中调用 `this.emit(...)`：
- `select(id)`: 若 `prev !== id` 或清除了 `unread`，调用 `this.emit(id)`（若 `prev` 非空且不同于 `id`，在 `batch` 里 `this.emit(prev)` 与 `this.emit(id)`）。
- `seed(threads)`: 整体包在 `this.batch(() => { ...; this.emit(t.thread_id); })` 中。
- `applyNotification(n)`: 所有返回 `true` 的分支均调用 `this.emit(threadId)`（`error` 归 `this.currentId ?? undefined`）。
- `setApproval(r)`: 末尾 `this.emit(r.params.thread_id)`。
- `setDraft(id, draft)`: 若值变化，更新并 `this.emit(id)`。
- `clearApproval(threadId)`: 若存在且原 `approval !== null || awaitingSince !== null`，清空并 `this.emit(threadId)`。
- `resetPagination(id)`: 更新后 `this.emit(id)`。
- `resetAllRuntimeStates(state)`: 更新后 `this.emit()`。
- `drop(id)`: 删除后 `this.emit(id)`，并清理未订阅的 `threadVersions`（保留已订阅者版本单调递增）。
- `reset()`: 清空后 `this.emit()`。
- `forgetPushStatuses()`: 清理后 `this.emit()`。

- [ ] **Step 4: 运行测试并验证类型检查**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts && npm run build`
Expected: PASS，0 error。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts
git commit -m "feat(desktop): add subscription, versioning, and batching to ThreadStore"
```

---

### Task 2: 为 `ThreadStore` 增加显式写方法（收敛外部裸写点）

**Interfaces:**
- Consumes: Task 1 的 `ThreadStore.emit` 与 `ThreadStore.batch`。
- Produces: `setSyncState`, `setRuntimeState`, `setCompacting`, `setInfo`, `setMode`, `setReasoningEffort`, `setDelegationWarning`, `setStatus`, `setOlderError`, `setSessionError`, `clearConnectionErrors`, `mutateThread`, `mutateSession`。

**Files:**
- Modify: `desktop/src/lib/threadStore.ts`
- Modify: `desktop/src/lib/threadStore.test.ts`

- [ ] **Step 1: 为所有新增显式写方法编写失败测试**

在 `desktop/src/lib/threadStore.test.ts` 中追加测试，验证：
1. `setSyncState("t1", "failed", "boom")` 同时写入 `syncState`、`syncError` 并触发 `t1` 与全局监听；
2. `setRuntimeState`、`setCompacting`、`setInfo`、`setMode`、`setReasoningEffort`、`setDelegationWarning`、`setStatus`、`setOlderError`、`setSessionError` 均更新字段并触发监听；
3. `clearConnectionErrors(pred)` 遍历所有 thread，仅当有实际清理时触发一次全局监听并返回 `true`，否则返回 `false` 且不触发监听；
4. `mutateThread(id, fn)` 与 `mutateSession(id, fn)` 在 `fn` 返回 `false` 时不发通知，返回 `void` 或 `true` 时触发 `emit(id)`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts`
Expected: FAIL（方法未定义）。

- [ ] **Step 3: 在 `desktop/src/lib/threadStore.ts` 实现上述显式写方法**

```ts
  setSyncState(id: string, state: ThreadView["syncState"], error?: string | null): void {
    const v = this.view(id);
    v.syncState = state;
    if (error !== undefined) v.syncError = error;
    this.emit(id);
  }

  setRuntimeState(id: string, state: RuntimeState, activationError?: string | null): void {
    const v = this.view(id);
    v.runtimeState = state;
    if (activationError !== undefined) v.activationError = activationError;
    this.emit(id);
  }

  setCompacting(id: string, compacting: boolean): void {
    const v = this.view(id);
    if (v.compacting === compacting) return;
    v.compacting = compacting;
    this.emit(id);
  }

  setInfo(id: string, info: ThreadView["info"]): void {
    this.view(id).info = info;
    this.emit(id);
  }

  setMode(id: string, mode: ThreadMode | null): void {
    const v = this.view(id);
    if (v.mode === mode) return;
    v.mode = mode;
    this.emit(id);
  }

  setReasoningEffort(id: string, effort: string | null): void {
    const v = this.view(id);
    if (v.reasoningEffort === effort) return;
    v.reasoningEffort = effort;
    this.emit(id);
  }

  setDelegationWarning(id: string, warning: DelegationWarning | null): void {
    this.view(id).delegationWarning = warning;
    this.emit(id);
  }

  setStatus(id: string, status: ThreadStatus): void {
    const v = this.view(id);
    v.status = status;
    this.emit(id);
  }

  setOlderError(id: string, error: string | null): void {
    this.view(id).olderError = error;
    this.emit(id);
  }

  setSessionError(id: string, msg: string | null): void {
    this.view(id).session.lastError = msg;
    this.emit(id);
  }

  clearConnectionErrors(clearFn: (session: Session) => boolean): boolean {
    let cleared = false;
    this.batch(() => {
      for (const [id, v] of this.views) {
        if (clearFn(v.session)) {
          cleared = true;
          this.emit(id);
        }
      }
    });
    return cleared;
  }

  mutateThread(id: string, fn: (view: ThreadView) => boolean | void): void {
    const res = fn(this.view(id));
    if (res !== false) this.emit(id);
  }

  mutateSession(id: string, fn: (session: Session) => boolean | void): void {
    const res = fn(this.view(id).session);
    if (res !== false) this.emit(id);
  }
```

- [ ] **Step 4: 运行测试并验证编译**

Run: `cd desktop && npx vitest run src/lib/threadStore.test.ts && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/threadStore.ts desktop/src/lib/threadStore.test.ts
git commit -m "feat(desktop): add explicit reactive mutation methods to ThreadStore"
```

---

### Task 3: 为 `SubagentRailStore` 增加订阅与版本号机制

**Interfaces:**
- Consumes: `desktop/src/lib/subagents.ts` 中的 `SubagentRailStore`。
- Produces: `SubagentRailStore` 新增 `subscribe`, `subscribeThread`, `getVersion`, `getThreadVersion` 方法，`set` / `applyNotification` / `drop` 自动广播。

**Files:**
- Modify: `desktop/src/lib/subagents.ts`
- Modify: `desktop/src/lib/subagents.test.ts`

- [ ] **Step 1: 在 `desktop/src/lib/subagents.test.ts` 中编写失败测试**

追加 `SubagentRailStore reactivity` 用例：验证 `set`、`applyNotification`、`drop` 分别递增全局版本与对应 `threadId` 版本、触发订阅回调、取消订阅后不再触发，且不影响其他 `threadId` 的监听者。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/subagents.test.ts`
Expected: FAIL。

- [ ] **Step 3: 在 `desktop/src/lib/subagents.ts` 的 `SubagentRailStore` 中实现订阅与版本号**

沿用与 `ThreadStore` 一致的轻量订阅器模式：
- `private version = 0`
- `private threadVersions = new Map<string, number>()`
- `private listeners = new Set<() => void>()`
- `private threadListeners = new Map<string, Set<() => void>>()`
- `subscribe(listener)` / `subscribeThread(threadId, listener)` / `getVersion()` / `getThreadVersion(threadId)`
- `private emit(threadId: string)` 在 `set()` 与 `drop()`（仅当 `this.byThread.delete(threadId)` 返回 `true` 时）调用。

- [ ] **Step 4: 运行测试并验证编译**

Run: `cd desktop && npx vitest run src/lib/subagents.test.ts && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/subagents.ts desktop/src/lib/subagents.test.ts
git commit -m "feat(desktop): add reactive subscription and versioning to SubagentRailStore"
```

---

### Task 4: 新增 `useThreadStore.ts`（React 19 `useSyncExternalStore` 桥接 Hooks）

**Interfaces:**
- Consumes: Task 1–3 的 `ThreadStore` 与 `SubagentRailStore`。
- Produces: `desktop/src/hooks/useThreadStore.ts` 导出 `useThreadStoreVersion`, `useThreadVersion`, `useSubagentRailVersion`。

**Files:**
- Create: `desktop/src/hooks/useThreadStore.ts`
- Create: `desktop/src/hooks/useThreadStore.test.tsx`

- [ ] **Step 1: 编写失败测试 `desktop/src/hooks/useThreadStore.test.tsx`**

使用 `@testing-library/react` 的 `renderHook` 与 `act` 验证：
1. `useThreadStoreVersion(store)` 在任意 thread 写入时触发重渲染并返回新版本号；
2. `useThreadVersion(store, "t1")` 仅在 `"t1"` 写入时重渲染，写入 `"t2"` 时不触发重渲染；当 `threadId` 为 `null` 时返回 `0` 且不订阅；
3. `useSubagentRailVersion(railStore, "t1")` 仅在 `"t1"` 的 rail 变化时重渲染，写入 `"t2"` 时不触发重渲染。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useThreadStore.test.tsx`
Expected: FAIL（模块不存在）。

- [ ] **Step 3: 实现 `desktop/src/hooks/useThreadStore.ts`**

```ts
import { useCallback, useSyncExternalStore } from "react";
import type { ThreadStore } from "../lib/threadStore";
import type { SubagentRailStore } from "../lib/subagents";

const NOOP_UNSUBSCRIBE = () => {};
const NOOP_SUBSCRIBE = () => NOOP_UNSUBSCRIBE;
const ZERO_SNAPSHOT = () => 0;

/** 订阅 ThreadStore 全局版本：任意会话状态变化时触发重渲染。 */
export function useThreadStoreVersion(store: ThreadStore): number {
  const subscribe = useCallback((cb: () => void) => store.subscribe(cb), [store]);
  const getSnapshot = useCallback(() => store.getVersion(), [store]);
  return useSyncExternalStore(subscribe, getSnapshot, getSnapshot);
}

/** 订阅单个会话版本：仅在该 threadId 发生变化时触发重渲染。 */
export function useThreadVersion(store: ThreadStore, threadId: string | null): number {
  const subscribe = useCallback(
    (cb: () => void) => (threadId ? store.subscribeThread(threadId, cb) : NOOP_UNSUBSCRIBE),
    [store, threadId],
  );
  const getSnapshot = useCallback(
    () => (threadId ? store.getThreadVersion(threadId) : 0),
    [store, threadId],
  );
  return useSyncExternalStore(
    threadId ? subscribe : NOOP_SUBSCRIBE,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
  );
}

/** 订阅指定会话的 SubagentRailStore 版本。 */
export function useSubagentRailVersion(
  railStore: SubagentRailStore,
  threadId: string | null,
): number {
  const subscribe = useCallback(
    (cb: () => void) => (threadId ? railStore.subscribeThread(threadId, cb) : NOOP_UNSUBSCRIBE),
    [railStore, threadId],
  );
  const getSnapshot = useCallback(
    () => (threadId ? railStore.getThreadVersion(threadId) : 0),
    [railStore, threadId],
  );
  return useSyncExternalStore(
    threadId ? subscribe : NOOP_SUBSCRIBE,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
    threadId ? getSnapshot : ZERO_SNAPSHOT,
  );
}
```

- [ ] **Step 4: 运行测试并验证编译**

Run: `cd desktop && npx vitest run src/hooks/useThreadStore.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/hooks/useThreadStore.ts desktop/src/hooks/useThreadStore.test.tsx
git commit -m "feat(desktop): add useSyncExternalStore hooks for ThreadStore and SubagentRailStore"
```

---

### Task 5: 移除 `useProcessState` 与 `useSettingsState` 的 `force` 依赖

**Interfaces:**
- Consumes: `App.tsx` 中的 `setCurrentError`（本步同步改用 `store.setSessionError`）。
- Produces: `useProcessState` 与 `useSettingsState` 不再接收 `force` 参数，内部 0 处 `force()`。

**Files:**
- Modify: `desktop/src/hooks/useProcessState.ts`
- Modify: `desktop/src/hooks/useSettingsState.ts`
- Modify: `desktop/src/hooks/useSettingsState.test.tsx`
- Modify: `desktop/src/App.tsx`（先挂载 `useThreadStoreVersion(store)`，更新 `setCurrentError` 及这两个 hook 的调用点）

- [ ] **Step 1: 在 `App.tsx` 提前挂载 `useThreadStoreVersion(store)` 并升级 `setCurrentError`**

在 `desktop/src/App.tsx` 中：
1. 引入并调用 `useThreadStoreVersion(store)` 与 `useSubagentRailVersion(railStore, currentId)`（先与 `force` 共存，保证迁移过程全程可回退、全绿）。
2. 将 `setCurrentError`（原 `L963-966`）改为：
   ```ts
   const setCurrentError = (msg: string) => {
     if (store.currentId) store.setSessionError(store.currentId, msg);
   };
   ```

- [ ] **Step 2: 清理 `useProcessState.ts`**

- 从 `UseProcessStateDeps` 移除 `force` 字段（原 `L38`）。
- 删除 `refreshProcesses` 中 `setProcesses(r.processes)` 后的冗余 `force((v) => v + 1)`（原 `L107`）。
- 同步更新 `App.tsx` 中 `useProcessState(...)` 调用点，去掉 `force`。

- [ ] **Step 3: 清理 `useSettingsState.ts` 与 `useSettingsState.test.tsx`**

- 从 `UseSettingsStateDeps` 移除 `force` 字段（原 `L60`）。
- 删除 `L188, L229, L248` 三处 `setCurrentError(formatError(e))` 后的 `force((v) => v + 1)`（`setCurrentError` 已通过 `store.setSessionError` 自动触发订阅更新）。
- 同步更新 `desktop/src/hooks/useSettingsState.test.tsx` 与 `App.tsx` 调用点，移除 `force`。

- [ ] **Step 4: 运行单测与构建检查**

Run: `cd desktop && npx vitest run src/hooks/useSettingsState.test.tsx src/App.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/hooks/useProcessState.ts desktop/src/hooks/useSettingsState.ts desktop/src/hooks/useSettingsState.test.tsx desktop/src/App.tsx
git commit -m "refactor(desktop): remove force() dependency from useProcessState and useSettingsState"
```

---

### Task 6: 移除 `useSessionState` 与 `useHandshakeRecovery` 的 `force` 依赖

**Interfaces:**
- Consumes: Task 2 的 `store.clearConnectionErrors` 与 Task 3 的 `SubagentRailStore` 订阅机制。
- Produces: `useSessionState` 与 `useHandshakeRecovery` 不再接收 `force` 参数，内部 0 处 `force()`。

**Files:**
- Modify: `desktop/src/hooks/useSessionState.ts`
- Modify: `desktop/src/hooks/useSessionState.test.tsx`
- Modify: `desktop/src/hooks/useHandshakeRecovery.ts`
- Modify: `desktop/src/hooks/useHandshakeRecovery.test.ts`
- Modify: `desktop/src/App.tsx`

- [ ] **Step 1: 清理 `useSessionState.ts` 与 `useSessionState.test.tsx`**

- 从 `UseSessionStateDeps` 移除 `force` 字段（原 `L78`）。
- 删除 `L287`（`railStore.set(...)` 已自动广播）、`L309`、`L337`（`setCurrentError(...)` 已自动广播）三处 `force((v) => v + 1)`。
- 同步更新 `desktop/src/hooks/useSessionState.test.tsx` 与 `App.tsx` 中 `useSessionState(...)` 调用点。

- [ ] **Step 2: 清理 `useHandshakeRecovery.ts` 与 `useHandshakeRecovery.test.ts`**

- 从 deps 接口移除 `force` 字段（原 `L153`）。
- 将 `L343-347` 的手写遍历清理替换为：
  ```ts
  store.clearConnectionErrors(clearConnectionErrorFrom);
  ```
- 检查 `useHandshakeRecovery.ts` 中是否还有直接写 `store.view(...)` 字段的点，若有则改为对应的 `ThreadStore` 显式写方法或 `store.batch(...)`。
- 同步更新 `desktop/src/hooks/useHandshakeRecovery.test.ts` 与 `App.tsx` 调用点。

- [ ] **Step 3: 运行相关测试与构建**

Run: `cd desktop && npx vitest run src/hooks/useSessionState.test.tsx src/hooks/useHandshakeRecovery.test.ts src/App.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 4: 提交**

```bash
git add desktop/src/hooks/useSessionState.ts desktop/src/hooks/useSessionState.test.tsx desktop/src/hooks/useHandshakeRecovery.ts desktop/src/hooks/useHandshakeRecovery.test.ts desktop/src/App.tsx
git commit -m "refactor(desktop): remove force() dependency from useSessionState and useHandshakeRecovery"
```

---

### Task 7: 移除 `useNotificationRouter` 的 `force` 依赖

**Interfaces:**
- Consumes: Task 1 `ThreadStore.applyNotification` / `setApproval` 与 Task 3 `SubagentRailStore.applyNotification`。
- Produces: `useNotificationRouter` 不再接收 `force` 参数，内部 0 处 `force()`。

**Files:**
- Modify: `desktop/src/hooks/useNotificationRouter.ts`
- Modify: `desktop/src/hooks/useNotificationRouter.test.ts`
- Modify: `desktop/src/App.tsx`

- [ ] **Step 1: 清理 `useNotificationRouter.ts` 中的全部 8 处 `force()` 与参数**

逐项核对并移除：
1. deps 接口移除 `force`（原 `L60`）。
2. `L348`（`railStore.applyNotification(...)` 后）：`SubagentRailStore` 已自动通知，删除 `force`。
3. `L434, L447, L460`（`sess.setPinned(...)` 后）：`useState` setter 已驱动渲染，删除 `force`。
4. `L483`（`setTagOverrides(...)` 后）：`useState` setter 已驱动渲染，删除 `force`。
5. `L494`（`store.applyNotification(n)` 后）：`ThreadStore.applyNotification` 已在有可见变化及 `turn/completed` 时自动 `emit`，改为直接调用 `store.applyNotification(n)`，并更新上方注释（移除旧 `force()` 提及）。
6. `L529`（`store.setApproval(owned)` 后）：`ThreadStore.setApproval` 已自动 `emit`，删除 `force`。

- [ ] **Step 2: 更新 `useNotificationRouter.test.ts` 与 `App.tsx`**

- 从 `useNotificationRouter.test.ts` 移除传入的 `force: () => {}`。
- 从 `App.tsx` 调用 `createNotificationRouter(...)` 时移除 `force`。

- [ ] **Step 3: 运行测试与构建**

Run: `cd desktop && npx vitest run src/hooks/useNotificationRouter.test.ts src/App.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 4: 提交**

```bash
git add desktop/src/hooks/useNotificationRouter.ts desktop/src/hooks/useNotificationRouter.test.ts desktop/src/App.tsx
git commit -m "refactor(desktop): remove force() dependency from useNotificationRouter"
```

---

### Task 8: 迁移 `App.tsx` 全部裸写点并彻底删除 `const [, force] = useState(0)`

**Interfaces:**
- Consumes: Task 1–4 的 `ThreadStore` 显式写方法、`batch()`、`useThreadStoreVersion`、`useSubagentRailVersion`。
- Produces: 整个 `desktop/src/` 非测试代码中 `force(` 数量降至 **0**。

**Files:**
- Modify: `desktop/src/App.tsx`
- Modify: `desktop/src/lib/session.ts`（如存在过时 `force(` 注释则同步清理）

- [ ] **Step 1: 全量扫描 `App.tsx` 中对 `ThreadView` / `Session` 的直接字段赋值与方法调用**

运行检索确认每一处写入点（`v.syncState =`, `v.runtimeState =`, `view.compacting =`, `view.mode =`, `view.reasoningEffort =`, `view.info =`, `v.olderError =`, `v.hasOlder =`, `v.oldestItemId =`, `v.loadingOlder =`, `view.status =`, `v.syncError =`, `v.activationError =`, `session.apply(...)`, `session.reset()`, `session.clearTurn()`, `session.prependOlder(...)`, `session.lastError =`）。

- [ ] **Step 2: 将全部裸写点迁移到 `ThreadStore` 显式写方法或 `store.batch` / `mutateThread` / `mutateSession`**

规则：
- 单字段写 → 对应 `store.setSyncState` / `store.setRuntimeState` / `store.setCompacting` / `store.setMode` / `store.setReasoningEffort` / `store.setInfo` / `store.setStatus` / `store.setOlderError` / `store.setSessionError`。
- 同一函数内连续写多个字段（如 `selectThread` 收尾写 `syncState + mode + reasoningEffort + hasOlder + oldestItemId`）→ 包在 `store.batch(() => { ... })` 或 `store.mutateThread(id, (v) => { ... })` 中，确保只触发一次重渲染。
- `Session` 写操作（`apply`、`reset`、`clearTurn`、`prependOlder` 等）→ 走 `store.mutateSession(id, (s) => { ... })`。

- [ ] **Step 3: 删除 `App.tsx` 顶层 `const [, force] = useState(0)` 及全部 100 处 `force(` 调用**

同时检查 `desktop/src/lib/session.ts` 中的 1 处 `force(`（若为注释则更新为说明由 `ThreadStore` 订阅驱动）。

- [ ] **Step 4: 验证全仓 `force(` 计数归零 & 全量单测和构建通过**

Run:
```bash
cd desktop && npm test && npm run build
python3 -c '
import glob, re
hits = []
for p in glob.glob("desktop/src/**/*.ts*", recursive=True):
    if ".test." in p or ".spec." in p: continue
    for i, l in enumerate(open(p), 1):
        if "force(" in l: hits.append((p, i, l.strip()))
print("Remaining force( count:", len(hits))
for h in hits: print(" ", h)
assert len(hits) == 0
'
```
Expected: `Remaining force( count: 0`，`npm test` 与 `npm run build` 全绿。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/App.tsx desktop/src/lib/session.ts
git commit -m "refactor(desktop): eliminate force() across App.tsx via reactive ThreadStore"
```

---

### Task 9: 创建 `AppServicesContext` 及单测

**Interfaces:**
- Consumes: `ThreadStore`, `SubagentRailStore`, `ClientRegistry`, 以及既有 RPC 代理类型（`RemoteCall`, `RemoteInvoke`, `ModelCall`, `SkillsCall`, `McpCall`, `WebSearchCall`, `RuntimeSettingsCall`, `RuntimeSettingsSubscribe`, `KanbanSettingsCall`, `FlagsCall`, `ImageCall`）。
- Produces: `desktop/src/contexts/AppServicesContext.tsx` 导出 `AppServices`, `AppServicesProvider`, `useAppServices`, `useOptionalAppServices`。

**Files:**
- Create: `desktop/src/contexts/AppServicesContext.tsx`
- Create: `desktop/src/contexts/AppServicesContext.test.tsx`

- [ ] **Step 1: 编写失败测试 `desktop/src/contexts/AppServicesContext.test.tsx`**

测试覆盖：
1. 未包 Provider 时 `useOptionalAppServices()` 返回 `null`，`useAppServices()` 抛出清晰错误；
2. 包裹 `AppServicesProvider` 后两者均返回同一 `AppServices` 引用；
3. 当传入同一 memoized value 时子组件不会因无关父重渲染而收到新引用。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/contexts/AppServicesContext.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 实现 `desktop/src/contexts/AppServicesContext.tsx`**

从实际定义文件导入所有精确类型（核实 `SettingsDialog.tsx`、`App.tsx` 的 import 路径），导出 `AppServices`、`AppServicesProvider`、`useAppServices`、`useOptionalAppServices`。

- [ ] **Step 4: 运行测试并验证编译**

Run: `cd desktop && npx vitest run src/contexts/AppServicesContext.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/contexts/AppServicesContext.tsx desktop/src/contexts/AppServicesContext.test.tsx
git commit -m "feat(desktop): add AppServicesContext for stable RPC and store access"
```

---

### Task 10: 将 `App.tsx` 与 `SettingsDialog` 接入 `AppServicesContext`

**Interfaces:**
- Consumes: Task 9 的 `AppServicesProvider`、`useOptionalAppServices`。
- Produces: `SettingsDialog` 优先使用显式 props、缺省回退 `AppServicesContext`；`App.tsx` 用 `AppServicesProvider` 包裹主树且不再向 `<SettingsDialog>` 透传 10 个服务 props。

**Files:**
- Modify: `desktop/src/components/SettingsDialog.tsx`
- Modify: `desktop/src/components/SettingsDialog.test.tsx`（补充一条通过 `AppServicesProvider` 注入服务而无需直传 props 的用例）
- Modify: `desktop/src/App.tsx`

- [ ] **Step 1: 在 `SettingsDialog.test.tsx` 增加一条 Context 注入测试**

验证在 `AppServicesProvider` 内渲染 `<SettingsDialog>` 时，不传 `modelCall` / `skillsCall` / `mcpCall` 等 props 也能正常工作；同时当显式传入 prop 时优先使用 prop 覆盖。

- [ ] **Step 2: 运行该测试确认失败**

Run: `cd desktop && npx vitest run src/components/SettingsDialog.test.tsx`
Expected: 新用例 FAIL。

- [ ] **Step 3: 改造 `SettingsDialog.tsx` 与 `App.tsx`**

- 在 `SettingsDialog.tsx` 内调用 `const services = useOptionalAppServices();`，将以下 10 个服务 prop 解析为 `prop ?? services?.xxx`：
  `remoteCall`, `hostInvoke`, `modelCall`, `skillsCall`, `mcpCall`, `websearchCall`, `runtimeSettingsCall`, `runtimeSettingsSubscribe`, `flagsCall`, `kanbanSettingsCall`。
- 在 `App.tsx` 中用 `useRef` + `useMemo(..., [])` 构造稳定的 `appServices` 对象（各代理函数通过 ref 转发到最新实现，保证 Context value 引用恒定），用 `<AppServicesProvider value={appServices}>` 包裹顶层 JSX，并从 `<SettingsDialog ... />` 中移除上述 10 个已由 Context 提供的 props。

- [ ] **Step 4: 运行测试与构建**

Run: `cd desktop && npx vitest run src/components/SettingsDialog.test.tsx src/App.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/SettingsDialog.tsx desktop/src/components/SettingsDialog.test.tsx desktop/src/App.tsx
git commit -m "refactor(desktop): wire SettingsDialog to AppServicesContext"
```

---

### Task 11: 创建 `WorkspaceActionsContext` 及单测

**Interfaces:**
- Consumes: `ThreadSidebar.tsx` 动作回调的精确签名（`TagId` 等类型）。
- Produces: `desktop/src/contexts/WorkspaceActionsContext.tsx` 导出 `WorkspaceActions`, `WorkspaceActionsProvider`, `useWorkspaceActions`, `useOptionalWorkspaceActions`。

**Files:**
- Create: `desktop/src/contexts/WorkspaceActionsContext.tsx`
- Create: `desktop/src/contexts/WorkspaceActionsContext.test.tsx`

- [ ] **Step 1: 编写失败测试 `desktop/src/contexts/WorkspaceActionsContext.test.tsx`**

覆盖：`useOptionalWorkspaceActions()` 无 Provider 返回 `null`、`useWorkspaceActions()` 无 Provider 抛错、有 Provider 时透传完整动作表。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/contexts/WorkspaceActionsContext.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 实现 `desktop/src/contexts/WorkspaceActionsContext.tsx`**

严格对齐 `ThreadSidebar.tsx:L342-413` 的每个回调签名：
`onSelect`, `onRename`, `onDelete`, `onFork`, `onTogglePin`, `onReorderPinned`, `onSetTag`, `onSetLeadAvatar?`, `onBatchDelete?`, `onBatchTogglePin?`, `onBatchSetTag?`, `onBatchFork?`, `onCreateGroup`, `onUpdateGroup`, `onSetGroupMembers`, `onDeleteGroup`, `onError`, `onNew`, `onRemoveWorkspace`, `onBrowse`, `onOpenKanban?`, `onAddKanban?`, `onRemoveKanban?`, `onOpenSettings`, `onLinkFolder`, `onUnlinkFolder`。

- [ ] **Step 4: 运行测试并验证编译**

Run: `cd desktop && npx vitest run src/contexts/WorkspaceActionsContext.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/contexts/WorkspaceActionsContext.tsx desktop/src/contexts/WorkspaceActionsContext.test.tsx
git commit -m "feat(desktop): add WorkspaceActionsContext for sidebar and workspace callbacks"
```

---

### Task 12: 将 `App.tsx` 与 `ThreadSidebar` 接入 `WorkspaceActionsContext`

**Interfaces:**
- Consumes: Task 11 的 `WorkspaceActionsProvider`、`useOptionalWorkspaceActions`。
- Produces: `ThreadSidebar` 所有动作回调 props 改为可选并回退到 `WorkspaceActionsContext`；`App.tsx` 传给 `<ThreadSidebar>` 的 props 数量降至 **≤ 18**。

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx`（补充 Context 注入单测）
- Modify: `desktop/src/App.tsx`

- [ ] **Step 1: 在 `ThreadSidebar.test.tsx` 增加一条通过 `WorkspaceActionsProvider` 渲染的用例**

不传 `onSelect` / `onNew` / `onOpenSettings` 等动作 props，仅通过 `WorkspaceActionsProvider` 注入，点击会话与按钮验证回调被触发。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx`
Expected: 新用例 FAIL。

- [ ] **Step 3: 改造 `ThreadSidebar.tsx` 与 `App.tsx`**

- 在 `ThreadSidebar.tsx` 中将全部 26 个动作 props 改为可选（`?`），并在组件体开头通过 `const ctxActions = useOptionalWorkspaceActions();` 解析每个回调：`const onSelect = onSelectProp ?? ctxActions?.onSelect ?? NOOP;`（可选功能如 `onOpenKanban` / `onAddKanban` / `onRemoveKanban` / `onSetLeadAvatar` / `onBatch*` 保持 `prop ?? ctxActions?.xxx`，确保 `undefined` 时依然隐藏对应菜单项）。
- 在 `App.tsx` 中用 `useRef` + `useMemo(..., [])` 构造稳定的 `workspaceActions` 对象，用 `<WorkspaceActionsProvider value={workspaceActions}>` 包裹，并将 `<ThreadSidebar ... />` 调用点收敛为仅传纯数据/UI props（≤ 18 个）。

- [ ] **Step 4: 运行测试、核实 props 数量与构建**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/App.test.tsx && npm run build`
Expected: PASS，且 `<ThreadSidebar` 传递的 props ≤ 18。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx desktop/src/App.tsx
git commit -m "refactor(desktop): wire ThreadSidebar to WorkspaceActionsContext"
```

---

### Task 13: 抽离 `useThreadSelection` Hook 与单测

**Interfaces:**
- Consumes: `store`, `rpc`, `sess`, `proc`, `railStore`, `trace`, 缓存与状态回调。
- Produces: `desktop/src/hooks/useThreadSelection.ts` 导出 `useThreadSelection(deps)`，返回 `selectThread`, `loadOlderItems`, `readTailIntoView`, `ensureRuntimeActive`, `warmRef`, `inFlightResumeRef`, `pendingResumesRef`, `selectionRevisionRef`, `syncWatchdogsRef`, `resetSelectionState`。

**Files:**
- Create: `desktop/src/hooks/useThreadSelection.ts`
- Create: `desktop/src/hooks/useThreadSelection.test.tsx`
- Modify: `desktop/src/App.tsx`

- [ ] **Step 1: 编写 `desktop/src/hooks/useThreadSelection.test.tsx` 核心行为测试**

覆盖 4 个关键契约：
1. `selectThread` 更新 `store.currentId` 并通过 `ThreadStore` 通知订阅者；
2. 连续快速切换 `t1 → t2` 时，较早的 `t1` 慢响应受 `selectionRevision` 保护不会覆盖 `t2`；
3. `loadOlderItems` 成功时前插消息并更新分页状态，失败时通过 `store.setOlderError` 写错误；
4. `ensureRuntimeActive` 对 `cold` 会话触发激活并置为 `active`，对已 `active` 会话直接返回。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useThreadSelection.test.tsx`
Expected: FAIL（模块不存在）。

- [ ] **Step 3: 将 `App.tsx` 中的 `selectThread`、`loadOlderItems`、`readTailIntoView`、`ensureRuntimeActive` 及相关 refs 完整迁入 `desktop/src/hooks/useThreadSelection.ts`**

并在 `App.tsx` 中替换为调用 `useThreadSelection(...)`，移除旧实现与 `ensureRuntimeActiveRef` 等冗余转发 ref。

- [ ] **Step 4: 运行单测与全量回归**

Run: `cd desktop && npx vitest run src/hooks/useThreadSelection.test.tsx src/App.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/hooks/useThreadSelection.ts desktop/src/hooks/useThreadSelection.test.tsx desktop/src/App.tsx
git commit -m "refactor(desktop): extract useThreadSelection hook from App.tsx"
```

---

### Task 14: 抽离 `useThreadMutations` Hook 与单测

**Interfaces:**
- Consumes: `store`, `rpc`, `sess`, `selection`（`selectThread` / `warmRef` 等）, `setCurrentError`, `railStore`。
- Produces: `desktop/src/hooks/useThreadMutations.ts` 导出 `useThreadMutations(deps)`，返回 `newThread`, `deleteThreadInternal`, `deleteThread`, `renameThread`, `forkThread`, `onTogglePin`, `onReorderPinned`, `onSetTag`, `handleSetLeadAvatar`, `saveTagName`, `batchDeleteThreads`, `batchTogglePin`, `batchSetTag`, `batchForkThreads`, `setThreadMode`, `changeModel`, `changeReasoningEffort`, `removeWorkspace`, `browseWorkspace`, `linkFolder`, `unlinkFolder`。

**Files:**
- Create: `desktop/src/hooks/useThreadMutations.ts`
- Create: `desktop/src/hooks/useThreadMutations.test.tsx`
- Modify: `desktop/src/App.tsx`

- [ ] **Step 1: 编写 `desktop/src/hooks/useThreadMutations.test.tsx` 核心行为测试**

覆盖 4 个关键契约：
1. `newThread(cwd)` 发起 `thread/start` 后写入 `ThreadStore` 并选中新会话；
2. `onTogglePin` 乐观更新 `pinned`，RPC 失败时回滚到旧值并写入错误；
3. `deleteThread` 成功时从 `store.drop(id)` 清理并刷新列表；
4. `setThreadMode` 写入 `store.setMode` 并在失败时报告错误。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useThreadMutations.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 将会话/工作区变更逻辑从 `App.tsx` 迁入 `desktop/src/hooks/useThreadMutations.ts`**

在 `App.tsx` 中替换为 `const mutations = useThreadMutations(...)`，并直接接入 `workspaceActions`。

- [ ] **Step 4: 运行单测与全量回归**

Run: `cd desktop && npx vitest run src/hooks/useThreadMutations.test.tsx src/App.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/hooks/useThreadMutations.ts desktop/src/hooks/useThreadMutations.test.tsx desktop/src/App.tsx
git commit -m "refactor(desktop): extract useThreadMutations hook from App.tsx"
```

---

### Task 15: 抽离 `useComposerActions` Hook 与单测

**Interfaces:**
- Consumes: `store`, `rpc`, `selection`（`ensureRuntimeActive` / `selectThread`）, `mutations`（`setThreadMode` / `changeModel` 等）, `setCurrentError`, `imageCall`。
- Produces: `desktop/src/hooks/useComposerActions.ts` 导出 `useComposerActions(deps)`，返回 `send`, `onSlashCommand`, `runCompact`, `handleRetryCompact`, `pickIntoSession`, `pickImagesOnRemote`, `installSuperpowers`, `stopTurn`。

**Files:**
- Create: `desktop/src/hooks/useComposerActions.ts`
- Create: `desktop/src/hooks/useComposerActions.test.tsx`
- Modify: `desktop/src/App.tsx`

- [ ] **Step 1: 编写 `desktop/src/hooks/useComposerActions.test.tsx` 核心行为测试**

覆盖 4 个关键契约：
1. `send` 在空闲会话发 `turn/start`，在运行中且无附件时发 `turn/interject`；
2. `runCompact` 在途期间置 `view.compacting = true`，结束后复位为 `false` 并清理分页游标；
3. `onSlashCommand("/clear")` 调用清空并复位 `Session` 与分页；
4. `send` 失败时将错误写入 `ThreadStore` 且不遗留卡死的运行状态。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/hooks/useComposerActions.test.tsx`
Expected: FAIL。

- [ ] **Step 3: 将发送、命令、压缩、附件选择逻辑从 `App.tsx` 迁入 `desktop/src/hooks/useComposerActions.ts`**

在 `App.tsx` 中替换为 `const composer = useComposerActions(...)`。

- [ ] **Step 4: 运行单测与全量回归**

Run: `cd desktop && npx vitest run src/hooks/useComposerActions.test.tsx src/App.test.tsx && npm run build`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/hooks/useComposerActions.ts desktop/src/hooks/useComposerActions.test.tsx desktop/src/App.tsx
git commit -m "refactor(desktop): extract useComposerActions hook from App.tsx"
```

---

### Task 16: 清理 `App.tsx` 转发 Ref 与瘦身收口

**Interfaces:**
- Consumes: Task 13–15 抽离后的 3 个编排 hooks。
- Produces: 干净的 `App.tsx`（行数 < 3,000），移除仅用于破循环的转发 ref（如 `ensureRuntimeActiveRef`, `changeDraftRef`, `changeDetailTabRef` 等），保留的异步闭包 ref 均有清晰注释。

**Files:**
- Modify: `desktop/src/App.tsx`

- [ ] **Step 1: 审计 `App.tsx` 中所有剩余 `useRef`**

列出 `App.tsx` 全部 `useRef` 声明，逐个甄别：
- 仅用于破循环、现在可通过 hook 声明顺序直接访问的转发 ref → 直接删除。
- 跨异步通知/连接生命周期闭包必须读取最新值的 ref → 保留并确保注释清晰。
- 确认 `App.tsx` 总行数 < 3,000；若仍略高于 3,000，可将 `App.tsx` 中独立的 RPC 代理构造辅助（原 `L1327-1642`）抽为 `desktop/src/hooks/useAppServices.ts` 进一步收口。

- [ ] **Step 2: 运行全量前端测试与构建**

Run: `cd desktop && npm test && npm run build`
Expected: PASS。

- [ ] **Step 3: 检查 `App.tsx` 行数**

Run: `wc -l desktop/src/App.tsx`
Expected: < 3,000 行。

- [ ] **Step 4: 提交**

```bash
git add desktop/src/App.tsx desktop/src/hooks/
git commit -m "refactor(desktop): clean up forwarding refs and slim down App.tsx"
```

---

### Task 17: 全量门禁验收与进度文档同步

**Interfaces:**
- Consumes: Task 1–16 全部变更。
- Produces: 全部 Spec §6 验收标准通过证据；如 `docs/project-management/` 有对应模块条目则同步更新。

**Files:**
- Modify: `docs/project-management/` 下对应模块文件（若适用）

- [ ] **Step 1: 逐项执行 Spec §6 的机器验收门禁**

```bash
# 1. 全量单测
cd desktop && npm test

# 2. TypeScript + Vite 构建
cd desktop && npm run build

# 3. 确认零新增运行时依赖
git diff main -- desktop/package.json

# 4. 确认非测试代码 force( 计数为 0
python3 -c '
import glob
hits = []
for p in glob.glob("desktop/src/**/*.ts*", recursive=True):
    if ".test." in p or ".spec." in p: continue
    for i, l in enumerate(open(p), 1):
        if "force(" in l: hits.append((p, i, l.strip()))
assert len(hits) == 0, f"Found force(): {hits}"
print("OK: 0 force( calls in non-test files")
'

# 5. 确认 5 个既有 hooks 无 force 参数
python3 -c '
import re
hooks = [
    "desktop/src/hooks/useProcessState.ts",
    "desktop/src/hooks/useSettingsState.ts",
    "desktop/src/hooks/useSessionState.ts",
    "desktop/src/hooks/useHandshakeRecovery.ts",
    "desktop/src/hooks/useNotificationRouter.ts",
]
for p in hooks:
    txt = open(p).read()
    assert not re.search(r"\bforce\b", txt), f"Found force in {p}"
print("OK: 0 force references in existing 5 hooks")
'

# 6. 确认 App.tsx 行数 < 3000
wc -l desktop/src/App.tsx
```

- [ ] **Step 2: 核对 `<ThreadSidebar` 传递的 props 数量 ≤ 18**

检查 `desktop/src/App.tsx` 中 `<ThreadSidebar ... />` JSX 块，确认仅传入纯数据/局部 UI props（≤ 18 个）。

- [ ] **Step 3: 同步项目进度文档（若适用）并提交**

检查 `docs/project-management/README.md` 与对应桌面模块文档，如有对应条目按规范更新并提交。
