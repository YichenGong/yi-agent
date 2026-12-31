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
    const request = vi
      .fn()
      .mockImplementationOnce(() => new Promise((done) => { resolveFirst = done; }))
      .mockImplementationOnce(() => new Promise((done) => { resolveSecond = done; }));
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

    let p1!: Promise<unknown>;
    let p2!: Promise<unknown>;
    act(() => {
      p1 = result.current.refreshThreads();
      p2 = result.current.refreshThreads();
    });
    // 发起端写 RPC 后的主动刷新与广播回来的 thread/listChanged 撞在一起时，只发一次 listAll。
    expect(request).toHaveBeenCalledTimes(1);
    expect(p1).toBe(p2);

    await act(async () => {
      resolveFirst({ groups: [{ workspace: "/a", exists: true, threads: [] }], pinned: [] });
      await Promise.all([p1, p2]);
    });

    // 上一轮完成后，新的刷新必须正常发出第二次请求。
    let p3!: Promise<unknown>;
    act(() => {
      p3 = result.current.refreshThreads();
    });
    expect(request).toHaveBeenCalledTimes(2);
    await act(async () => {
      resolveSecond({ groups: [{ workspace: "/b", exists: true, threads: [] }], pinned: [] });
      await p3;
    });
    expect(result.current.groups).toEqual([{ workspace: "/b", exists: true, threads: [] }]);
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

  it("sends ifNoneMatch on remote after receiving etag and skips re-seed on unchanged", async () => {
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
    // 命中 304 时跳过重复 seed。
    expect(seedSpy).toHaveBeenCalledTimes(1);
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
