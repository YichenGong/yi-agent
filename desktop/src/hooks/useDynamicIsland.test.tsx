/** @vitest-environment jsdom */
import { act, renderHook, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ThreadStore } from "../lib/threadStore";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";
import { useDynamicIsland, type UseDynamicIslandDeps } from "./useDynamicIsland";

const invokeSpy = vi.hoisted(() => vi.fn(async () => undefined));
const listenSpy = vi.hoisted(() => vi.fn(async () => () => {}));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeSpy }));
vi.mock("@tauri-apps/api/event", () => ({ listen: listenSpy }));

function makeDeps(overrides: Partial<UseDynamicIslandDeps> = {}): UseDynamicIslandDeps {
  return {
    islandEnabled: true,
    setIslandEnabled: vi.fn(),
    islandTouchedRef: { current: false },
    rpcCall: vi.fn(async () => ({})) as never,
    setCurrentError: vi.fn(),
    isMobile: false,
    store: new ThreadStore(),
    groups: [],
    pinned: [],
    currentId: null,
    summaryVersion: 0,
    activeSlotRef: { current: "local" },
    ensureSlotConnectedRef: { current: vi.fn(async () => ({}) as never) },
    focusSlotRef: { current: vi.fn() },
    selectThread: vi.fn(async () => undefined),
    ...overrides,
  };
}

/** 冲掉动态 import 与 invoke 的异步微任务，再断言 IPC 是否发出。 */
async function flush() {
  await act(async () => {
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

beforeEach(() => {
  invokeSpy.mockClear();
  listenSpy.mockReset();
  listenSpy.mockImplementation((async () => () => {}) as never);
});

afterEach(() => {
  restoreTauriHost();
});

describe("useDynamicIsland", () => {
  it("纯浏览器宿主（!isTauriRuntime）即使开关为 true 也不上报 island_report", async () => {
    restoreTauriHost();
    renderHook(() => useDynamicIsland(makeDeps()));
    await flush();
    expect(invokeSpy).not.toHaveBeenCalled();
  });

  it("Tauri 宿主下开关为 true 时会上报 island_report", async () => {
    stubTauriHost();
    renderHook(() => useDynamicIsland(makeDeps()));
    await waitFor(() =>
      expect(invokeSpy).toHaveBeenCalledWith("island_report", expect.anything()),
    );
  });

  it("Windows 上即使开关为 true 也整段不注册（灵动岛是 macOS 专属浮窗）", async () => {
    stubTauriHost();
    const ua = vi
      .spyOn(window.navigator, "userAgent", "get")
      .mockReturnValue("Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36");
    try {
      renderHook(() => useDynamicIsland(makeDeps()));
      await flush();
      // 上报不发出，跳转监听也不注册：每帧重试 island_report 只会白烧 IPC。
      expect(invokeSpy).not.toHaveBeenCalled();
      expect(listenSpy).not.toHaveBeenCalled();
    } finally {
      ua.mockRestore();
    }
  });

  it("依赖不收敛的普通重渲染不重算模型（不调 store.peek）", async () => {
    // 旧实现无依赖数组：App 每重渲染一次就跑一遍 O(N) 的
    // collectIslandInputs（每会话一次 store.peek）+ buildIslandModel。
    // 现在显式依赖 [islandEnabled, groups, pinned, currentId, summaryVersion]：
    // 这些输入不变时 effect 不得重跑。
    stubTauriHost();
    const store = new ThreadStore();
    const summary = {
      thread_id: "t1",
      cwd: "/w",
      model: "m",
      created_at: 0,
      updated_at: 0,
      title: "one",
    };
    store.seed([summary]);
    const peekSpy = vi.spyOn(store, "peek");
    const deps = makeDeps({
      store,
      groups: [{ workspace: "/w", exists: true, threads: [summary] }],
    });
    const { rerender } = renderHook(
      ({ tick }: { tick: number }) => {
        void tick;
        return useDynamicIsland(deps);
      },
      { initialProps: { tick: 0 } },
    );
    await flush();
    const afterMount = peekSpy.mock.calls.length;
    expect(afterMount).toBeGreaterThan(0);

    // 普通重渲染：渲染输入（deps 对象、tick）换了身份，但依赖列表里的值全不变。
    rerender({ tick: 1 });
    rerender({ tick: 2 });
    await flush();
    expect(peekSpy.mock.calls.length).toBe(afterMount);
  });

  it("summaryVersion 递增且 store 元状态变化时重新上报（任务完成不被漏掉）", async () => {
    // 判别性：`status` / `unread` 挂在可变的 ThreadStore 上，`groups`/`pinned`
    // 引用不变；没有 `summaryVersion` 做失效信号时，把依赖写成 [groups, pinned]
    // 会让「任务跑完」永远不进 effect。这里模拟真实接线：store.setStatus 改
    // 元状态，宿主递增 summaryVersion 并重渲染。
    stubTauriHost();
    const store = new ThreadStore();
    const summary = {
      thread_id: "t1",
      cwd: "/w",
      model: "m",
      created_at: 0,
      updated_at: 0,
      title: "one",
    };
    store.seed([summary]);
    const deps = makeDeps({ store, groups: [{ workspace: "/w", exists: true, threads: [summary] }] });
    const { rerender } = renderHook(
      ({ summaryVersion }: { summaryVersion: number }) =>
        useDynamicIsland({ ...deps, summaryVersion }),
      { initialProps: { summaryVersion: 0 } },
    );
    await waitFor(() => expect(invokeSpy).toHaveBeenCalledTimes(1));
    invokeSpy.mockClear();

    // 流式 delta 场景：store 内部变但 summaryVersion 不变 → 不重算、不上报。
    rerender({ summaryVersion: 0 });
    await flush();
    expect(invokeSpy).not.toHaveBeenCalled();

    // turn 结束：setStatus 改 store 元状态，宿主递增 summaryVersion → 必须上报。
    store.setStatus("t1", "running");
    rerender({ summaryVersion: 1 });
    await waitFor(() =>
      expect(invokeSpy).toHaveBeenCalledWith("island_report", {
        model: expect.objectContaining({
          running: [expect.objectContaining({ threadId: "t1" })],
        }),
      }),
    );
  });

  it("summaryVersion 递增但模型未变时不重复发 IPC（islandModelsEqual 去重仍在）", async () => {
    stubTauriHost();
    const store = new ThreadStore();
    const summary = {
      thread_id: "t1",
      cwd: "/w",
      model: "m",
      created_at: 0,
      updated_at: 0,
      title: "one",
    };
    store.seed([summary]);
    const deps = makeDeps({ store, groups: [{ workspace: "/w", exists: true, threads: [summary] }] });
    const { rerender } = renderHook(
      ({ summaryVersion }: { summaryVersion: number }) =>
        useDynamicIsland({ ...deps, summaryVersion }),
      { initialProps: { summaryVersion: 0 } },
    );
    await waitFor(() => expect(invokeSpy).toHaveBeenCalledTimes(1));
    invokeSpy.mockClear();

    // summaryVersion 变化触发 effect 重算，但模型逐字段相等 → 不发第二次 IPC。
    rerender({ summaryVersion: 1 });
    await flush();
    expect(invokeSpy).not.toHaveBeenCalled();
  });
  describe("island://open-thread 跳转", () => {
    function captureListener() {
      let handler: ((event: { payload: unknown }) => void) | null = null;
      listenSpy.mockImplementation((async (
        _event: string,
        cb: (event: { payload: unknown }) => void,
      ) => {
        handler = cb;
        return () => {};
      }) as never);
      return () => handler;
    }

    it("跨槽位且建连成功：先 ensureSlotConnected，再 focusSlot，最后 selectThread", async () => {
      stubTauriHost();
      const getHandler = captureListener();
      const order: string[] = [];
      const ensure = vi.fn(async (slot: string) => {
        order.push(`ensure:${slot}`);
        return {} as never;
      });
      const focus = vi.fn((slot: string) => {
        order.push(`focus:${slot}`);
      });
      const select = vi.fn(async (id: string) => {
        order.push(`select:${id}`);
        return undefined;
      });
      renderHook(() =>
        useDynamicIsland(
          makeDeps({
            activeSlotRef: { current: "local" },
            ensureSlotConnectedRef: { current: ensure },
            focusSlotRef: { current: focus },
            selectThread: select,
          }),
        ),
      );
      await waitFor(() => expect(getHandler()).not.toBeNull());
      getHandler()!({ payload: { slot: "gpu", threadId: "t-gpu" } });
      await flush();
      expect(order).toEqual(["ensure:gpu", "focus:gpu", "select:t-gpu"]);
      expect(select).toHaveBeenCalledWith("t-gpu", { reveal: true });
    });

    it("跨槽位但建连失败：不 focus、不 selectThread（留在当前槽位看错误 banner）", async () => {
      stubTauriHost();
      const getHandler = captureListener();
      const ensure = vi.fn(async () => null);
      const focus = vi.fn();
      const select = vi.fn(async () => undefined);
      renderHook(() =>
        useDynamicIsland(
          makeDeps({
            activeSlotRef: { current: "local" },
            ensureSlotConnectedRef: { current: ensure },
            focusSlotRef: { current: focus },
            selectThread: select,
          }),
        ),
      );
      await waitFor(() => expect(getHandler()).not.toBeNull());
      getHandler()!({ payload: { slot: "gpu", threadId: "t-gpu" } });
      await flush();
      expect(ensure).toHaveBeenCalledWith("gpu");
      expect(focus).not.toHaveBeenCalled();
      expect(select).not.toHaveBeenCalled();
    });

    it("同槽位跳转：不 ensure、不 focus，直接 selectThread", async () => {
      stubTauriHost();
      const getHandler = captureListener();
      const ensure = vi.fn(async () => ({}) as never);
      const focus = vi.fn();
      const select = vi.fn(async () => undefined);
      renderHook(() =>
        useDynamicIsland(
          makeDeps({
            activeSlotRef: { current: "local" },
            ensureSlotConnectedRef: { current: ensure },
            focusSlotRef: { current: focus },
            selectThread: select,
          }),
        ),
      );
      await waitFor(() => expect(getHandler()).not.toBeNull());
      // 旧裸字符串形态按当前槽位处理。
      getHandler()!({ payload: "t-local" });
      await flush();
      expect(ensure).not.toHaveBeenCalled();
      expect(focus).not.toHaveBeenCalled();
      expect(select).toHaveBeenCalledWith("t-local", { reveal: true });
    });
  });
});
