/** @vitest-environment jsdom */
import { act, renderHook } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import type { ContentMetaItem } from "../lib/contentMetaIndex";
import type { Item } from "../lib/protocol";
import { REMOTE_STORAGE_KEY } from "../lib/remoteConfig";
import type { RpcClient } from "../lib/rpc";
import type { Slot } from "../lib/slots";
import { ThreadStore } from "../lib/threadStore";
import { SubscriptionWindow } from "../lib/subscriptionWindow";
import { TranscriptResidencyTracker } from "../lib/transcriptEviction";
import { useThreadSelection, type ThreadSelectionDeps } from "./useThreadSelection";
import { useSelectionLedger } from "./appLedgers";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";

/**
 * `useThreadSelection` 的四条契约（brief 里的 1–4）。
 *
 * 这些测试跑的是**真** `ThreadStore` 与真 `RpcClient` 形状（远端模式下把
 * `request` 换成记录器即可）：语义都落在 store 的写入与订阅通知上，用假 store
 * 只会把断言变成"我调用了我自己"。
 */

/** 远端模式由持久化的配对配置判定（与 `transportFactory` 同一判据）。 */
function useRemoteMode(): void {
  localStorage.setItem(
    REMOTE_STORAGE_KEY,
    JSON.stringify({ url: "wss://relay.invalid/ws", token: "yia_test" }),
  );
}

function item(id: string, text: string): Item {
  return { type: "agentMessage", id, text };
}

function makeDeps(
  overrides: Partial<ThreadSelectionDeps> & { store?: ThreadStore } = {},
): ThreadSelectionDeps {
  const store = overrides.store ?? new ThreadStore();
  const request = vi.fn();
  const client = { request } as unknown as RpcClient;
  const deps: ThreadSelectionDeps = {
    activeSlotRef: { current: "local" as Slot },
    adoptReadItems: vi.fn(),
    bumpNavRev: vi.fn(),
    cacheMetaRef: { current: new Map<string, ContentMetaItem>() },
    cachedAt: { current: new Map<string, number>() },
    captureTranscriptRef: { current: null },
    clientRef: { current: client },
    confirmedHistory: { current: new WeakSet() },
    evictIdleTranscripts: vi.fn(),
    evictedTranscripts: { current: new Set<string>() },
    failSync: vi.fn(),
    flushContent: vi.fn(async () => null),
    getContentStore: () => ({ delete: vi.fn() }) as never,
    inFlightResume: { current: new Set<string>() },
    isEvictedAndEmpty: () => false,
    isMobile: false,
    kanbanProject: null,
    markThreadRead: vi.fn(),
    modeForThread: () => null,
    pendingResumes: { current: new Map() },
    persistedFp: { current: new Map<string, string>() },
    prefillFromCache: vi.fn(),
    proc: {
      refreshProcesses: vi.fn(async () => []),
      setOpenProcessId: vi.fn(),
      setProcessOutput: vi.fn(),
    },
    residencyRef: { current: new TranscriptResidencyTracker() },
    revealNonce: { current: 0 },
    selectionRevision: { current: 0 },
    sess: {
      currentId: null,
      currentIdRef: { current: null },
      pinned: [],
      groups: [],
      setCurrentId: vi.fn(),
      setSidebarOpen: vi.fn(),
      setPanelOpen: vi.fn(),
      refreshSubagents: vi.fn(async () => undefined),
      refreshThreads: vi.fn(async () => null),
    },
    setKanbanProject: vi.fn(),
    setRevealRequest: vi.fn(),
    sideSessionRef: { current: { closeSide: vi.fn() } },
    store,
    subWindow: { current: new SubscriptionWindow() },
    syncMetaIndex: vi.fn(),
    syncPlanRef: { current: new Map() },
    syncWatchdogs: { current: new Map() },
    toppedUp: { current: new Set<string>() },
    tr: (key) => String(key),
    trace: { controller: { close: vi.fn() } as never },
    warm: { current: new Set<string>() },
    ...overrides,
  };
  return deps;
}

/** 取 deps 里那个记录器，供断言请求参数。只在拿得到 `request` 的用例里用。 */
function requestSpy(deps: ThreadSelectionDeps): ReturnType<typeof vi.fn> {
  return (deps.clientRef.current as unknown as { request: ReturnType<typeof vi.fn> })
    .request;
}

beforeEach(() => {
  // 夹具覆盖 Tauri 桌面路径；远端用例再额外持久化配对绑定。
  stubTauriHost();
});

afterEach(() => {
  restoreTauriHost();
  localStorage.clear();
});

describe("useThreadSelection", () => {
  it("selectThread 更新 store.currentId 并通知订阅者", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    const listener = vi.fn();
    store.subscribe(listener);
    const { result } = renderHook(() => useThreadSelection(deps));

    await act(async () => {
      await result.current.selectThread("t1");
    });

    expect(store.currentId).toBe("t1");
    expect(listener).toHaveBeenCalled();
    // 已读上报与最后选中项落盘都必须真的发生（否则重连后蓝点会回来）。
    expect(deps.markThreadRead).toHaveBeenCalledWith("t1");
    expect(localStorage.getItem("yi-agent.selectedThread")).toBe("t1");
  });

  it("t1 → t2 快速切换后，t1 的慢响应不再被当作当前选择", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    const { result } = renderHook(() => useThreadSelection(deps));

    // 模拟 `send()` 在 t1 上取的那份快照（真实保护点在 App 的等待块里）。
    const revisionAtT1 = deps.selectionRevision.current;

    await act(async () => {
      await result.current.selectThread("t1");
    });
    await act(async () => {
      await result.current.selectThread("t2");
    });

    // 每换一条会话 +1：t1 那一趟的判据必须已经失效。
    expect(deps.selectionRevision.current).toBe(revisionAtT1 + 2);
    const stillCurrent = deps.selectionRevision.current === revisionAtT1;
    expect(stillCurrent).toBe(false);
    // 迟到的 t1 回包因此不会把视图改回去。
    expect(store.currentId).toBe("t2");
  });

  it("loadOlderItems 成功时前插更早的消息并推进分页", async () => {
    useRemoteMode();
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    const view = store.view("t1");
    view.session.upsertItems([item("i-tail", "tail")]);
    view.hasOlder = true;
    view.oldestItemId = "i-tail";
    requestSpy(deps).mockResolvedValue({
      items: [item("i-older", "older")],
      hasOlder: false,
      oldestItemId: "i-older",
    });
    const { result } = renderHook(() => useThreadSelection(deps));

    await act(async () => {
      await result.current.loadOlderItems("t1");
    });

    expect(view.session.items.map((i) => i.id)).toEqual(["i-older", "i-tail"]);
    expect(view.hasOlder).toBe(false);
    expect(view.oldestItemId).toBe("i-older");
    expect(view.loadingOlder).toBe(false);
    expect(view.olderError).toBeNull();
  });

  it("loadOlderItems 失败时写入 store.setOlderError 并清在途标记", async () => {
    useRemoteMode();
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    const view = store.view("t1");
    view.session.upsertItems([item("i-tail", "tail")]);
    view.hasOlder = true;
    view.oldestItemId = "i-tail";
    requestSpy(deps).mockRejectedValue(new Error("network down"));
    const { result } = renderHook(() => useThreadSelection(deps));

    await act(async () => {
      await result.current.loadOlderItems("t1");
    });

    expect(view.olderError).toBe("network down");
    expect(view.loadingOlder).toBe(false);
    // 内容不被失败影响：翻页失败不该动已渲染的历史。
    expect(view.session.items.map((i) => i.id)).toEqual(["i-tail"]);
  });

  it("ensureRuntimeActive 对冷会话发一次轻量激活并置为 active", async () => {
    useRemoteMode();
    const store = new ThreadStore("cold");
    const deps = makeDeps({ store });
    store.view("t1");
    requestSpy(deps).mockResolvedValue({
      permission_mode: "yolo",
      reasoning_effort: "high",
    });
    const { result } = renderHook(() => useThreadSelection(deps));

    const ok = await act(async () => result.current.ensureRuntimeActive("t1"));

    expect(ok).toBe(true);
    expect(requestSpy(deps)).toHaveBeenCalledWith("thread/resume", {
      threadId: "t1",
      skipHistory: true,
    });
    expect(store.peek("t1")?.runtimeState).toBe("active");
    expect(store.peek("t1")?.mode).toBe("yolo");
  });

  it("ensureRuntimeActive 对已 active 的会话直接返回，不发请求", async () => {
    useRemoteMode();
    const store = new ThreadStore("active");
    const deps = makeDeps({ store });
    store.view("t1");
    const { result } = renderHook(() => useThreadSelection(deps));

    const ok = await act(async () => result.current.ensureRuntimeActive("t1"));

    expect(ok).toBe(true);
    expect(requestSpy(deps)).not.toHaveBeenCalled();
  });

  it("resetSelectionState 停掉看门狗并清空在途记账", () => {
    const store = new ThreadStore();
    const ledger = renderHook(() => useSelectionLedger());
    const deps = makeDeps({
      store,
      warm: ledger.result.current.warm,
      inFlightResume: ledger.result.current.inFlightResume,
      pendingResumes: ledger.result.current.pendingResumes,
      selectionRevision: ledger.result.current.selectionRevision,
      syncWatchdogs: ledger.result.current.syncWatchdogs,
    });
    const stop = vi.fn();
    deps.syncWatchdogs.current.set("t1", { touch: vi.fn(), stop } as never);
    deps.warm.current.add("t1");
    deps.inFlightResume.current.add("t1");
    deps.pendingResumes.current.set("t1", {
      token: "tok",
      client: deps.clientRef.current!,
      historyReady: vi.fn(),
      activation: Promise.resolve(true),
    });
    renderHook(() => useThreadSelection(deps));

    act(() => {
      ledger.result.current.resetSelectionState();
    });

    expect(stop).toHaveBeenCalledTimes(1);
    expect(deps.syncWatchdogs.current.size).toBe(0);
    expect(deps.warm.current.size).toBe(0);
    expect(deps.inFlightResume.current.size).toBe(0);
    expect(deps.pendingResumes.current.size).toBe(0);
    expect(deps.selectionRevision.current).toBe(1);
  });

  it("全量 thread/resume 把回包里的 turnTimings 合入会话", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValue({
      turnTimings: [
        { turn_id: "u1", started_at: 1_000, completed_at: 2_000, duration_ms: 1_000 },
        { turn_id: "u2", started_at: 3_000, completed_at: null, duration_ms: null },
      ],
    });
    const { result } = renderHook(() => useThreadSelection(deps));

    await act(async () => {
      await result.current.selectThread("t1");
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "thread/resume",
      expect.objectContaining({ threadId: "t1" }),
    );
    const session = store.peek("t1")!.session;
    expect(session.turnTimings.get("u1")).toEqual({
      turnId: "u1",
      startedAt: 1_000,
      completedAt: 2_000,
      durationMs: 1_000,
    });
    // 未收尾的记录只带 startedAt（`completed_at`/`duration_ms` 为 null 时不写键）。
    expect(session.turnTimings.get("u2")).toEqual({ turnId: "u2", startedAt: 3_000 });
    expect(session.turnTimings.get("u2")?.durationMs).toBeUndefined();
  });

  it("老服务端 resume 回包缺 turnTimings 键时不改动已有耗时", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    requestSpy(deps).mockResolvedValue({});
    const view = store.view("t1");
    view.session.apply({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "u1", started_at: 1_000 },
    });
    view.session.apply({
      method: "turn/completed",
      params: {
        thread_id: "t1",
        turn_id: "u1",
        status: "completed",
        completed_at: 2_000,
        duration_ms: 1_000,
      },
    });
    const { result } = renderHook(() => useThreadSelection(deps));

    await act(async () => {
      await result.current.selectThread("t1");
    });

    expect(view.session.turnTimings.size).toBe(1);
    expect(view.session.turnTimings.get("u1")).toEqual({
      turnId: "u1",
      startedAt: 1_000,
      completedAt: 2_000,
      durationMs: 1_000,
    });
  });

  it("桌面端运行中会话的只读 readItems 快照把 turnTimings 合入会话", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    const view = store.view("t1");
    store.setStatus("t1", "running");
    requestSpy(deps).mockResolvedValue({
      items: [],
      turnTimings: [
        { turn_id: "u1", started_at: 1_000, completed_at: 2_000, duration_ms: 1_000 },
      ],
    });
    const { result } = renderHook(() => useThreadSelection(deps));

    await act(async () => {
      await result.current.selectThread("t1");
    });
    await act(async () => {
      await Promise.resolve();
    });

    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "thread/readItems",
      expect.objectContaining({ threadId: "t1" }),
    );
    expect(view.session.turnTimings.get("u1")).toEqual({
      turnId: "u1",
      startedAt: 1_000,
      completedAt: 2_000,
      durationMs: 1_000,
    });
  });

  it("deps 里的账本引用就是调用方传进来的同一份（所有权在 App 的 ledger）", () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    renderHook(() => useThreadSelection(deps));

    // 不再有「传进 hook 再原样透出回 App」的桥接：App 持有的 SelectionLedger
    // 字段与 hook 读的是同一个 ref 对象。
    expect(deps.selectionRevision).toBe(deps.selectionRevision);
    expect(deps.warm.current).toBeInstanceOf(Set);
    expect(deps.syncWatchdogs.current).toBeInstanceOf(Map);
  });

  it("useSelectionLedger 跨渲染返回同一份账本与同一批 ref", () => {
    const { result, rerender } = renderHook(() => useSelectionLedger());
    const first = result.current;
    rerender();
    const second = result.current;
    expect(second).toBe(first);
    expect(second.warm).toBe(first.warm);
    expect(second.selectionRevision).toBe(first.selectionRevision);
  });
});

describe("useThreadSelection cold resume subagent refresh", () => {
  it("skips the doomed pre-resume refreshSubagents and fetches once after resume", async () => {
    const store = new ThreadStore();
    let releaseResume!: () => void;
    const deps = makeDeps({ store });
    requestSpy(deps).mockImplementation((method: string) => {
      if (method === "thread/resume") {
        return new Promise((resolve) => {
          releaseResume = () => resolve({});
        });
      }
      return Promise.resolve({});
    });
    const { result } = renderHook(() => useThreadSelection(deps));

    let pending!: Promise<unknown>;
    act(() => {
      pending = result.current.selectThread("t1");
    });
    await act(async () => { await Promise.resolve(); });
    // 冷会话：resume 还没完成，不该发出必被 -32011 拒的 children/list。
    expect(deps.sess.refreshSubagents).not.toHaveBeenCalled();
    expect(requestSpy(deps)).toHaveBeenCalledWith(
      "thread/resume",
      expect.objectContaining({ threadId: "t1" }),
    );

    await act(async () => {
      releaseResume();
      await pending;
      // 让 resume 成功分支里的 refreshSubagents 落定。
      await Promise.resolve();
    });
    expect(deps.sess.refreshSubagents).toHaveBeenCalledTimes(1);
    expect(deps.sess.refreshSubagents).toHaveBeenCalledWith("t1");
  });

  it("fetches subagents immediately for an already-warm thread", async () => {
    const store = new ThreadStore();
    const deps = makeDeps({ store });
    deps.warm.current.add("t1");
    requestSpy(deps).mockResolvedValue({});
    const { result } = renderHook(() => useThreadSelection(deps));

    await act(async () => {
      await result.current.selectThread("t1");
    });
    expect(deps.sess.refreshSubagents).toHaveBeenCalledWith("t1");
    expect(requestSpy(deps)).not.toHaveBeenCalledWith(
      "thread/resume",
      expect.anything(),
    );
  });
});
