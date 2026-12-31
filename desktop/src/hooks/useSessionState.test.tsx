/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach, beforeEach } from "vitest";
import { renderHook, act, waitFor } from "@testing-library/react";
import { useSessionState } from "./useSessionState";
import { ThreadStore } from "../lib/threadStore";
import { SubagentRailStore } from "../lib/subagents";
import { REMOTE_STORAGE_KEY } from "../lib/remoteConfig";
import { THREAD_LIST_CACHE_KEY, readListCache } from "../lib/sessionCache";
import type { RpcClient } from "../lib/rpc";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";

// 宿主层的像素断言依赖真实布局，jsdom 下不可靠；位置的**真实**行为已由
// `ChatView` 的测试钉住。这里只钉存储语义：按会话分开、`undefined`（从没记过）
// 与 `null`（记过且当时贴底）不是一回事、删除会话即丢弃。
const mount = () =>
  renderHook(() =>
    useSessionState({
      rpc: () => null,
      store: new ThreadStore(),
      setCurrentError: vi.fn(),
      railStore: new SubagentRailStore(),
      initialListCache: null,
      pairingVersion: 0,
    }),
  );

describe("useSessionState view anchors", () => {
  it("ignores a late list response from a replaced client instead of caching it locally", async () => {
    localStorage.removeItem("yi-agent.desktop.threadListCache");
    let resolve!: (value: unknown) => void;
    let client = { request: () => new Promise((done) => { resolve = done; }) } as unknown as RpcClient;
    const { result } = renderHook(() => useSessionState({
      rpc: () => client, store: new ThreadStore(), setCurrentError: vi.fn(),
      railStore: new SubagentRailStore(), initialListCache: null, pairingVersion: 0,
      cacheLocal: () => true,
    }));
    let pending!: Promise<unknown>;
    act(() => { pending = result.current.refreshThreads(); });
    client = {} as RpcClient;
    await act(async () => {
      resolve({ groups: [{ workspace: "/old-host", exists: true, threads: [] }], pinned: [] });
      await pending;
    });
    expect(result.current.groups).toEqual([]);
    expect(localStorage.getItem("yi-agent.desktop.threadListCache")).toBeNull();
  });

  it("distinguishes never-recorded from recorded-at-bottom", () => {
    const { result } = mount();
    expect(result.current.anchorFor("t1")).toBeUndefined();
    act(() => result.current.rememberView("t1", null));
    expect(result.current.anchorFor("t1")).toBeNull();
  });

  it("keeps each thread's anchor separate", () => {
    const { result } = mount();
    act(() => {
      result.current.rememberView("t1", { itemId: "a", offset: -100 });
      result.current.rememberView("t2", { itemId: "b", offset: 0 });
    });
    expect(result.current.anchorFor("t1")).toEqual({ itemId: "a", offset: -100 });
    expect(result.current.anchorFor("t2")).toEqual({ itemId: "b", offset: 0 });
  });

  it("overwrites the anchor on every report", () => {
    const { result } = mount();
    act(() => result.current.rememberView("t1", { itemId: "a", offset: -100 }));
    act(() => result.current.rememberView("t1", { itemId: "z", offset: -20 }));
    expect(result.current.anchorFor("t1")).toEqual({ itemId: "z", offset: -20 });
  });

  it("forgets a deleted thread's anchor", () => {
    const { result } = mount();
    act(() => result.current.rememberView("t1", { itemId: "a", offset: 0 }));
    act(() => result.current.forgetView("t1"));
    expect(result.current.anchorFor("t1")).toBeUndefined();
  });

  it("coalesces concurrent refreshThreads calls on the same client, then allows a new call after completion", async () => {
    let resolveFirst!: (value: unknown) => void;
    let resolveSecond!: (value: unknown) => void;
    let resolveThird!: (value: unknown) => void;
    const request = vi
      .fn()
      .mockImplementationOnce(() => new Promise((done) => { resolveFirst = done; }))
      .mockImplementationOnce(() => new Promise((done) => { resolveSecond = done; }))
      .mockImplementationOnce(() => new Promise((done) => { resolveThird = done; }));
    const client = { request } as unknown as RpcClient;
    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => client,
        store: new ThreadStore(),
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: null,
        pairingVersion: 0,
      }),
    );

    const g1 = [{ workspace: "/a", exists: true, threads: [] }];
    const g2 = [{ workspace: "/b", exists: true, threads: [] }];
    let p1!: Promise<unknown>;
    let p2!: Promise<unknown>;
    act(() => {
      p1 = result.current.refreshThreads();
      p2 = result.current.refreshThreads();
    });
    // 发起端写 RPC 后的主动刷新与广播回来的 thread/listChanged 撞在一起时，只发一次 listAll；
    // 第二次调用不立即并发发请求，而是等第一次落定后由尾随重拉解析。
    expect(request).toHaveBeenCalledTimes(1);
    expect(p1).not.toBe(p2);

    await act(async () => {
      resolveFirst({ groups: g1, pinned: [] });
      await p1;
    });

    // 第一次落定后立即补发唯一一次尾随重拉。
    await waitFor(() => expect(request).toHaveBeenCalledTimes(2));
    let trailing: unknown;
    await act(async () => {
      resolveSecond({ groups: g2, pinned: [] });
      trailing = await p2;
    });
    expect(trailing).toEqual(g2);
    expect(result.current.groups).toEqual(g2);

    // 上一轮完成后，新的刷新必须正常发出第三次请求。
    let p3!: Promise<unknown>;
    act(() => {
      p3 = result.current.refreshThreads();
    });
    expect(request).toHaveBeenCalledTimes(3);
    await act(async () => {
      resolveThird({ groups: [{ workspace: "/c", exists: true, threads: [] }], pinned: [] });
      await p3;
    });
    expect(result.current.groups).toEqual([{ workspace: "/c", exists: true, threads: [] }]);
  });
});

describe("useSessionState refreshThreads trailing rerun", () => {
  type Deferred<T> = { promise: Promise<T>; resolve: (v: T) => void };
  const defer = <T,>(): Deferred<T> => {
    let resolve!: (v: T) => void;
    const promise = new Promise<T>((r) => {
      resolve = r;
    });
    return { promise, resolve };
  };

  const makeThread = (threadId: string) => ({
    thread_id: threadId,
    cwd: "/srv/proj",
    model: "m",
    created_at: 1,
    updated_at: 1,
  });

  const listAllResponse = (ids: string[], etag: string) => ({
    groups: [
      {
        workspace: "/srv/proj",
        exists: true,
        threads: ids.map(makeThread),
      },
    ],
    pinned: [],
    etag,
  });

  const mountWithRemote = (
    getRemote: () => RpcClient | null,
    store = new ThreadStore(),
  ) => {
    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => null,
        getClient: (slot) =>
          slot === ("srv-1" as string) ? getRemote() : null,
        activeSlot: "local",
        store,
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: null,
        pairingVersion: 0,
      }),
    );
    return result;
  };

  it("schedules a trailing thread/listAll when refreshThreads is called while one is in flight", async () => {
    const calls: Array<Deferred<unknown>> = [];
    const remoteClient = {
      request: vi.fn((method: string) => {
        if (method === "thread/listAll") {
          const d = defer<unknown>();
          calls.push(d);
          return d.promise;
        }
        return Promise.resolve({});
      }),
    } as unknown as RpcClient;

    const result = mountWithRemote(() => remoteClient);
    const p1 = result.current.refreshThreads("srv-1");
    expect(calls).toHaveLength(1);

    // 在飞期间连续触发两次刷新（模拟 newThread 的 listAll 未回时 turn/start 又触发刷新）。
    const p2 = result.current.refreshThreads("srv-1");
    const p3 = result.current.refreshThreads("srv-1");
    // 1 次在飞 + 2 次重叠调用合并为 1 次在飞请求，不并发打出多条 RPC。
    expect(calls).toHaveLength(1);

    // 第一次返回旧顺序 [t-old, t-spoken]。
    await act(async () => {
      calls[0].resolve(listAllResponse(["t-old", "t-spoken"], "v1:aaaaaaaaaaaaaaaa"));
      await p1;
    });

    // 应立即触发唯一一次尾随请求。
    await waitFor(() => expect(calls).toHaveLength(2));

    // 尾随请求返回 mark_input 后的新顺序 [t-spoken, t-old]。
    let results: Array<unknown> = [];
    await act(async () => {
      calls[1].resolve(listAllResponse(["t-spoken", "t-old"], "v1:bbbbbbbbbbbbbbbb"));
      results = await Promise.all([p2, p3]);
    });
    const ids = (res: unknown) =>
      (res as Array<{ threads: Array<{ thread_id: string }> }>)[0].threads.map(
        (t) => t.thread_id,
      );
    expect(ids(results[0])).toEqual(["t-spoken", "t-old"]);
    expect(ids(results[1])).toEqual(["t-spoken", "t-old"]);
    expect(calls).toHaveLength(2);
    // 按槽位只读 ref 暴露尾随结果，供通知路由判断未知会话。
    expect(
      result.current.groupsBySlotRef.current["srv-1"]?.[0].threads.map(
        (t) => t.thread_id,
      ),
    ).toEqual(["t-spoken", "t-old"]);
    expect(result.current.pinnedBySlotRef.current["srv-1"]).toEqual([]);
  });

  it("resolves the follow-up to null without sending a stale request when the slot client changed", async () => {
    const firstCall = defer<unknown>();
    const request = vi.fn((method: string) => {
      if (method === "thread/listAll") return firstCall.promise;
      return Promise.resolve({});
    });
    const clientA = { request } as unknown as RpcClient;
    const clientB = { request: vi.fn(() => Promise.resolve({})) } as unknown as RpcClient;
    let remote: RpcClient | null = clientA;

    const result = mountWithRemote(() => remote);
    const p1 = result.current.refreshThreads("srv-1");
    const p2 = result.current.refreshThreads("srv-1");
    expect(request).toHaveBeenCalledTimes(1);

    // 在飞期间客户端切换（或断开）：尾随重拉绝不能打到旧 client，也不能挂起 Promise。
    remote = null;

    let r1: unknown;
    let r2: unknown;
    await act(async () => {
      firstCall.resolve(listAllResponse(["t-old", "t-spoken"], "v1:aaaaaaaaaaaaaaaa"));
      [r1, r2] = await Promise.all([p1, p2]);
    });
    expect(r1).toBeNull();
    expect(r2).toBeNull();
    expect(request).toHaveBeenCalledTimes(1);
    expect((clientB.request as ReturnType<typeof vi.fn>)).not.toHaveBeenCalled();
  });

  it("resolves the follow-up to null when the slot switches to a new client mid-flight", async () => {
    const firstCall = defer<unknown>();
    const requestA = vi.fn((method: string) => {
      if (method === "thread/listAll") return firstCall.promise;
      return Promise.resolve({});
    });
    const requestB = vi.fn(() => Promise.resolve(listAllResponse(["t-new"], "v1:cccccccccccccccc")));
    const clientA = { request: requestA } as unknown as RpcClient;
    const clientB = { request: requestB } as unknown as RpcClient;
    let remote: RpcClient | null = clientA;

    const result = mountWithRemote(() => remote);
    const p1 = result.current.refreshThreads("srv-1");
    const p2 = result.current.refreshThreads("srv-1");
    remote = clientB;

    let r1: unknown;
    let r2: unknown;
    await act(async () => {
      firstCall.resolve(listAllResponse(["t-old"], "v1:aaaaaaaaaaaaaaaa"));
      [r1, r2] = await Promise.all([p1, p2]);
    });
    expect(r1).toBeNull();
    expect(r2).toBeNull();
    expect(requestA).toHaveBeenCalledTimes(1);
    // 切到新 client 后尾随重拉不再发旧请求，也不会擅自把新 client 的列表拉进来。
    expect(requestB).not.toHaveBeenCalled();
  });
});

describe("useSessionState listAll ETag", () => {
  beforeEach(stubTauriHost);
  afterEach(() => {
    restoreTauriHost();
    localStorage.removeItem(REMOTE_STORAGE_KEY);
    localStorage.removeItem(THREAD_LIST_CACHE_KEY);
  });

  const enableRemote = () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "tok" }),
    );
  };

  it("sends ifNoneMatch on remote after receiving etag and re-seeds on unchanged", async () => {
    enableRemote();
    const g1 = [{ workspace: "/a", exists: true, threads: [{ thread_id: "t1", cwd: "/a", model: "m", created_at: 1, updated_at: 1 }] }];
    const request = vi
      .fn()
      .mockResolvedValueOnce({ groups: g1, pinned: [], etag: "v1:aaaaaaaaaaaaaaaa" })
      .mockResolvedValueOnce({ unchanged: true, etag: "v1:aaaaaaaaaaaaaaaa" });
    const client = { request } as unknown as RpcClient;
    const store = new ThreadStore();
    const seedSpy = vi.spyOn(store, "seed");

    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => client,
        store,
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: null,
        pairingVersion: 0,
      }),
    );

    await act(async () => {
      await result.current.refreshThreads();
    });
    expect(request).toHaveBeenNthCalledWith(1, "thread/listAll", {});
    expect(result.current.listEtagRef.current).toBe("v1:aaaaaaaaaaaaaaaa");
    // 落盘改为 150ms 合并窗口的异步写：等到它落定再断言，并顺带钉住「只写一次」。
    await waitFor(() => expect(readListCache()?.etag).toBe("v1:aaaaaaaaaaaaaaaa"));
    expect(JSON.parse(localStorage.getItem(THREAD_LIST_CACHE_KEY) ?? "{}").etag).toBe(
      "v1:aaaaaaaaaaaaaaaa",
    );
    expect(seedSpy).toHaveBeenCalledTimes(1);

    let second: unknown;
    await act(async () => {
      second = await result.current.refreshThreads();
    });
    expect(request).toHaveBeenNthCalledWith(2, "thread/listAll", {
      ifNoneMatch: "v1:aaaaaaaaaaaaaaaa",
    });
    expect(second).toEqual(g1);
    // 命中 304 时活动槽位仍用缓存快照重播种（幂等）：这份快照可能是该槽位在
    // 非活动期间拿到的，切回后靠它把权威状态同步进 store。
    expect(seedSpy).toHaveBeenCalledTimes(2);
  });

  it("re-seeds ThreadStore from the cached snapshot when an unchanged reply lands on the active slot", async () => {
    enableRemote();
    const store = new ThreadStore();
    store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "turn-1" },
    });
    expect(store.peek("t1")?.status).toBe("running");
    expect(store.peek("t1")?.session.turnActive).toBe(true);

    const idleGroups = [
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
            status: "idle" as const,
          },
        ],
      },
    ];
    const request = vi
      .fn()
      .mockResolvedValueOnce({ groups: idleGroups, pinned: [], etag: "etag-idle" })
      .mockResolvedValueOnce({ unchanged: true, etag: "etag-idle" });
    const client = { request } as unknown as RpcClient;
    // 用户此刻看着远端槽位，本机槽位退居后台（复现「在别处看着会话跑完」的场景）。
    const activeSlotRef = { current: "remote-1" };

    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => client,
        getClient: (slot) => (slot === "local" ? client : null),
        activeSlotRef,
        store,
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: null,
        pairingVersion: 0,
      }),
    );

    // 非活动槽位：拉回 idle 快照与 ETag，只更新本槽位缓存，不碰共享 store。
    await act(async () => {
      await result.current.refreshThreads("local");
    });
    expect(result.current.groupsBySlot["local"]).toEqual(idleGroups);
    expect(store.peek("t1")?.status).toBe("running");
    // 等合并落盘的缓存写落定，避免定时器漏到后续用例里。
    await waitFor(() => expect(readListCache()?.etag).toBe("etag-idle"));

    // 切回本机槽位：推送状态锁已被清掉，下一次刷新只拿回 304（unchanged）。
    activeSlotRef.current = "local";
    store.forgetPushStatuses();
    await act(async () => {
      await result.current.refreshThreads("local");
    });
    expect(request).toHaveBeenNthCalledWith(2, "thread/listAll", {
      ifNoneMatch: "etag-idle",
    });

    // 304 不代表「无事可做」：缓存快照仍要喂给 store，把滞留的 running 翻回 idle。
    expect(store.peek("t1")?.status).toBe("idle");
    expect(store.peek("t1")?.session.turnActive).toBe(false);
  });

  it("clears listEtagRef when pairingVersion increments", async () => {
    enableRemote();
    const request = vi.fn().mockResolvedValue({
      groups: [{ workspace: "/b", exists: true, threads: [] }],
      pinned: [],
      etag: "v1:bbbbbbbbbbbbbbbb",
    });
    const client = { request } as unknown as RpcClient;

    const { result, rerender } = renderHook(
      ({ pairingVersion }) =>
        useSessionState({
          rpc: () => client,
          store: new ThreadStore(),
          setCurrentError: vi.fn(),
          railStore: new SubagentRailStore(),
          initialListCache: {
            version: 1,
            savedAt: 1,
            selectedId: null,
            groups: [{ workspace: "/a", exists: true, threads: [] }],
            pinned: [],
            etag: "v1:aaaaaaaaaaaaaaaa",
          },
          pairingVersion,
        }),
      { initialProps: { pairingVersion: 0 } },
    );

    expect(result.current.listEtagRef.current).toBe("v1:aaaaaaaaaaaaaaaa");
    rerender({ pairingVersion: 1 });
    expect(result.current.listEtagRef.current).toBeNull();

    await act(async () => {
      await result.current.refreshThreads();
    });
    expect(request).toHaveBeenCalledWith("thread/listAll", {});
  });

  it("never sends ifNoneMatch on non-remote desktop client", async () => {
    const request = vi.fn().mockResolvedValue({
      groups: [{ workspace: "/a", exists: true, threads: [] }],
      pinned: [],
      etag: "v1:aaaaaaaaaaaaaaaa",
    });
    const client = { request } as unknown as RpcClient;

    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => client,
        store: new ThreadStore(),
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: {
          version: 1,
          savedAt: 1,
          selectedId: null,
          groups: [{ workspace: "/a", exists: true, threads: [] }],
          pinned: [],
          etag: "v1:aaaaaaaaaaaaaaaa",
        },
        pairingVersion: 0,
      }),
    );

    await act(async () => {
      await result.current.refreshThreads();
    });
    expect(request).toHaveBeenCalledWith("thread/listAll", {});
  });
});

describe("useSessionState list cache write scheduling", () => {
  beforeEach(stubTauriHost);
  afterEach(() => {
    restoreTauriHost();
    localStorage.removeItem(REMOTE_STORAGE_KEY);
    localStorage.removeItem(THREAD_LIST_CACHE_KEY);
    localStorage.removeItem("yi-agent.desktop.threadListCache");
  });

  it("does not rewrite the desktop list cache when only currentId changes", async () => {
    const request = vi.fn().mockResolvedValueOnce({
      groups: [
        {
          workspace: "/a",
          exists: true,
          threads: [{ thread_id: "t1", cwd: "/a", model: "m", created_at: 1, updated_at: 1 }],
        },
      ],
      pinned: [],
    });
    const client = { request } as unknown as RpcClient;
    const store = new ThreadStore();
    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => client,
        store,
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: null,
        pairingVersion: 0,
        cacheLocal: () => true,
      }),
    );

    await act(async () => {
      await result.current.refreshThreads();
    });
    // 等这次刷新触发的唯一一次异步落盘完成。
    await waitFor(() =>
      expect(localStorage.getItem("yi-agent.desktop.threadListCache")).not.toBeNull(),
    );
    const writes = vi.spyOn(Storage.prototype, "setItem");
    act(() => result.current.setCurrentId("t1"));
    act(() => result.current.setCurrentId("t2"));
    await act(async () => {
      await new Promise((r) => setTimeout(r, 200));
    });
    expect(writes.mock.calls.filter(([k]) => k === "yi-agent.desktop.threadListCache")).toHaveLength(0);
    writes.mockRestore();
  });

  it("writes the remote list cache once after a refresh (no double write from the effect)", async () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "tok" }),
    );
    const request = vi.fn().mockResolvedValueOnce({
      groups: [
        {
          workspace: "/a",
          exists: true,
          threads: [{ thread_id: "t1", cwd: "/a", model: "m", created_at: 1, updated_at: 1 }],
        },
      ],
      pinned: [],
      etag: "v1:once",
    });
    const client = { request } as unknown as RpcClient;
    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => client,
        store: new ThreadStore(),
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: null,
        pairingVersion: 0,
      }),
    );
    const writes = vi.spyOn(Storage.prototype, "setItem");
    await act(async () => {
      await result.current.refreshThreads();
    });
    await waitFor(() => expect(readListCache()?.etag).toBe("v1:once"));
    await act(async () => {
      await new Promise((r) => setTimeout(r, 220));
    });
    expect(writes.mock.calls.filter(([k]) => k === THREAD_LIST_CACHE_KEY)).toHaveLength(1);
    writes.mockRestore();
  });
});

describe("useSessionState per-slot state", () => {
  const localGroups = [
    {
      workspace: "/local",
      exists: true,
      threads: [
        { thread_id: "local-t1", cwd: "/local", model: "m", created_at: 1, updated_at: 1 },
      ],
    },
  ];
  const gpuGroups = [
    {
      workspace: "/gpu",
      exists: true,
      threads: [
        { thread_id: "gpu-t1", cwd: "/gpu", model: "m", created_at: 1, updated_at: 1 },
      ],
    },
  ];
  const localPinned = [
    { thread_id: "local-pinned", cwd: "/local", model: "m", created_at: 1, updated_at: 1 },
  ];
  const gpuPinned = [
    { thread_id: "gpu-pinned", cwd: "/gpu", model: "m", created_at: 1, updated_at: 1 },
  ];

  function clientFor(
    groups: unknown[],
    pinned: unknown[],
    workspaces: Array<{ path: string; exists: boolean }>,
    runningSubagents = 0,
  ) {
    const request = vi.fn(async (method: string) => {
      if (method === "thread/listAll") {
        return { groups, pinned, running_subagents: runningSubagents };
      }
      if (method === "workspace/list") return { workspaces };
      return {};
    });
    return { request } as unknown as RpcClient & { request: ReturnType<typeof vi.fn> };
  }

  it("keeps groups/pinned/workspaces per slot and derives active views from it", async () => {
    localStorage.removeItem(THREAD_LIST_CACHE_KEY);
    const local = clientFor(localGroups, localPinned, [{ path: "/local", exists: true }], 2);
    const gpu = clientFor(gpuGroups, gpuPinned, [{ path: "/gpu", exists: true }], 5);
    const clients: Record<string, RpcClient> = { local, gpu };
    const store = new ThreadStore();
    const seedSpy = vi.spyOn(store, "seed");
    const { result, rerender } = renderHook(
      ({ activeSlot }: { activeSlot: string }) =>
        useSessionState({
          rpc: () => clients[activeSlot] ?? null,
          getClient: (slot) => clients[slot] ?? null,
          activeSlot,
          store,
          setCurrentError: vi.fn(),
          railStore: new SubagentRailStore(),
          initialListCache: null,
          pairingVersion: 0,
        }),
      { initialProps: { activeSlot: "local" as string } },
    );

    await act(async () => {
      await result.current.refreshThreads();
      await result.current.refreshThreads("gpu");
    });
    expect(result.current.groupsBySlot["local"]).toEqual(localGroups);
    expect(result.current.groupsBySlot["gpu"]).toEqual(gpuGroups);
    expect(result.current.pinnedBySlot["local"]).toEqual(localPinned);
    expect(result.current.pinnedBySlot["gpu"]).toEqual(gpuPinned);
    // 活动槽位仍是 local：对外 groups/pinned 是 local 的；gpu 刷新不 seed store、
    // 不改运行中 subagent 计数。
    expect(result.current.groups).toEqual(localGroups);
    expect(result.current.pinned).toEqual(localPinned);
    expect(result.current.runningSubagents).toBe(2);
    expect(seedSpy).toHaveBeenCalledTimes(1);
    expect(seedSpy.mock.calls[0][0]).toEqual(localGroups[0].threads);

    await act(async () => {
      await result.current.refreshWorkspaces();
      await result.current.refreshWorkspaces("gpu");
    });
    expect(result.current.workspaces).toEqual([{ path: "/local", exists: true }]);
    expect(result.current.localWorkspaces).toEqual([{ path: "/local", exists: true }]);
    expect(result.current.remoteWorkspacesBySlot["gpu"]).toEqual([
      { path: "/gpu", exists: true },
    ]);

    rerender({ activeSlot: "gpu" });
    expect(result.current.groups).toEqual(gpuGroups);
    expect(result.current.pinned).toEqual(gpuPinned);
    expect(result.current.workspaces).toEqual([{ path: "/gpu", exists: true }]);
    // 统一工作区视图永远要本机的最近目录：活动槽位切到远端后
    // `workspaces` 是远端视图，`localWorkspaces` 仍须是 LOCAL_SLOT 的那份，
    // 否则远端目录会被当成本机目录重复发射。
    expect(result.current.localWorkspaces).toEqual([{ path: "/local", exists: true }]);
    expect(result.current.groupsRef.current).toEqual(gpuGroups);
    expect(result.current.pinnedRef.current).toEqual(gpuPinned);
  });

  it("does not persist a remote slot's list into the desktop cache", async () => {
    // 上一个用例的 150ms 合并落盘可能还没触发：先等它落定再清，避免把旧写入
    // 误判成本次远端刷新的副作用。
    await act(async () => {
      await new Promise((r) => setTimeout(r, 200));
    });
    localStorage.removeItem(THREAD_LIST_CACHE_KEY);
    const local = clientFor(localGroups, localPinned, []);
    const gpu = clientFor(gpuGroups, gpuPinned, []);
    const clients: Record<string, RpcClient> = { local, gpu };
    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => clients["gpu"] ?? null,
        getClient: (slot) => clients[slot] ?? null,
        activeSlot: "gpu",
        store: new ThreadStore(),
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: null,
        pairingVersion: 0,
        cacheLocal: () => true,
      }),
    );
    await act(async () => {
      await result.current.refreshThreads("gpu");
    });
    await act(async () => {
      await new Promise((r) => setTimeout(r, 200));
    });
    expect(localStorage.getItem(THREAD_LIST_CACHE_KEY)).toBeNull();
  });

  it("clearSlot drops one slot and clearRemoteSlots drops every non-local slot", async () => {
    const local = clientFor(localGroups, localPinned, [{ path: "/local", exists: true }]);
    const gpu = clientFor(gpuGroups, gpuPinned, [{ path: "/gpu", exists: true }]);
    const other = clientFor(
      [{ workspace: "/other", exists: true, threads: [] }],
      [],
      [{ path: "/other", exists: true }],
    );
    const clients: Record<string, RpcClient> = { local, gpu, other };
    const { result } = renderHook(() =>
      useSessionState({
        rpc: () => clients["local"] ?? null,
        getClient: (slot) => clients[slot] ?? null,
        activeSlot: "local",
        store: new ThreadStore(),
        setCurrentError: vi.fn(),
        railStore: new SubagentRailStore(),
        initialListCache: null,
        pairingVersion: 0,
      }),
    );

    const fill = async () => {
      await act(async () => {
        await result.current.refreshThreads();
        await result.current.refreshThreads("gpu");
        await result.current.refreshThreads("other");
        await result.current.refreshWorkspaces("gpu");
        await result.current.refreshWorkspaces("other");
      });
    };
    await fill();
    expect(Object.keys(result.current.groupsBySlot).sort()).toEqual([
      "gpu",
      "local",
      "other",
    ]);

    act(() => result.current.clearSlot("gpu"));
    expect("gpu" in result.current.groupsBySlot).toBe(false);
    expect("gpu" in result.current.pinnedBySlot).toBe(false);
    expect("gpu" in result.current.remoteWorkspacesBySlot).toBe(false);
    expect("local" in result.current.groupsBySlot).toBe(true);

    await fill();
    act(() => result.current.clearRemoteSlots());
    expect(Object.keys(result.current.groupsBySlot)).toEqual(["local"]);
    expect(Object.keys(result.current.pinnedBySlot)).toEqual(["local"]);
    expect(Object.keys(result.current.remoteWorkspacesBySlot)).toEqual([]);
    expect(result.current.groups).toEqual(localGroups);
  });

  it("pairingVersion change clears every slot's lists and workspaces", async () => {
    const local = clientFor(localGroups, localPinned, [{ path: "/local", exists: true }]);
    const gpu = clientFor(gpuGroups, gpuPinned, [{ path: "/gpu", exists: true }]);
    const clients: Record<string, RpcClient> = { local, gpu };
    const { result, rerender } = renderHook(
      ({ pairingVersion }: { pairingVersion: number }) =>
        useSessionState({
          rpc: () => clients["local"] ?? null,
          getClient: (slot) => clients[slot] ?? null,
          activeSlot: "local",
          store: new ThreadStore(),
          setCurrentError: vi.fn(),
          railStore: new SubagentRailStore(),
          initialListCache: null,
          pairingVersion,
        }),
      { initialProps: { pairingVersion: 0 } },
    );
    await act(async () => {
      await result.current.refreshThreads();
      await result.current.refreshThreads("gpu");
      await result.current.refreshWorkspaces("gpu");
    });
    expect(Object.keys(result.current.groupsBySlot)).toContain("gpu");

    rerender({ pairingVersion: 1 });
    expect(Object.keys(result.current.groupsBySlot)).toEqual([]);
    expect(Object.keys(result.current.pinnedBySlot)).toEqual([]);
    expect(Object.keys(result.current.remoteWorkspacesBySlot)).toEqual([]);
  });
});
