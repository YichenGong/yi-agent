/** @vitest-environment jsdom */
import { describe, it, expect, vi } from "vitest";
import { renderHook, act } from "@testing-library/react";
import { useSessionState } from "./useSessionState";
import { ThreadStore } from "../lib/threadStore";
import { SubagentRailStore } from "../lib/subagents";
import type { RpcClient } from "../lib/rpc";

// 宿主层的像素断言依赖真实布局，jsdom 下不可靠；位置的**真实**行为已由
// `ChatView` 的测试钉住。这里只钉存储语义：按会话分开、`undefined`（从没记过）
// 与 `null`（记过且当时贴底）不是一回事、删除会话即丢弃。
const mount = () =>
  renderHook(() =>
    useSessionState({
      rpc: () => null,
      store: new ThreadStore(),
      force: vi.fn(),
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
      rpc: () => client, store: new ThreadStore(), force: vi.fn(), setCurrentError: vi.fn(),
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
        force: vi.fn(),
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
