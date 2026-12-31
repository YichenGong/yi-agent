/** @vitest-environment jsdom */
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ClientRegistry } from "../lib/clientRegistry";
import { act, cleanup, renderHook, waitFor } from "@testing-library/react";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { RpcClient } from "../lib/rpc";
import { SubagentRailStore } from "../lib/subagents";
import { ThreadStore } from "../lib/threadStore";
import { TranscriptResidencyTracker } from "../lib/transcriptEviction";
import type { ApprovalRequest } from "../lib/protocol";
import { useSessionState } from "./useSessionState";
import { useSlotSwitching } from "./useSlotSwitching";

const invokeSpy = vi.hoisted(() => vi.fn(async (): Promise<unknown> => undefined));
vi.mock("@tauri-apps/api/core", () => ({ invoke: invokeSpy }));

type Group = {
  workspace: string;
  exists: boolean;
  threads: Array<{
    thread_id: string;
    cwd: string;
    model: string;
    created_at: number;
    updated_at: number;
    /** 服务端权威状态；省略时 `ThreadStore.seed` 按 `idle` 处理。 */
    status?: string;
  }>;
};

const groupFor = (workspace: string): Group => ({
  workspace,
  exists: true,
  threads: [
    {
      thread_id: `${workspace}-t1`,
      cwd: workspace,
      model: "m",
      created_at: 1,
      updated_at: 1,
    },
  ],
});

/** 后台期间已跑完：`thread/listAll` 回报 `t1` 为 `idle` 的本机分组。 */
const idleLocalGroup = (threadId = "t1"): Group => ({
  workspace: "/local",
  exists: true,
  threads: [
    {
      thread_id: threadId,
      cwd: "/local",
      model: "m",
      created_at: 1,
      updated_at: 2,
      status: "idle",
    },
  ],
});

function makeClient(
  handlers: {
    groups?: Group[];
    workspaces?: { path: string; exists: boolean }[];
    runningSubagents?: number;
    /** `model/list` 回包的模型数（缺省空清单）。 */
    models?: unknown[];
    /** 设置后 `model/list` 抛出该错误（用来模拟 `-32027`）。 */
    modelListError?: string;
  } = {},
) {
  const request = vi.fn(async (method: string) => {
    if (method === "thread/listAll") {
      return {
        groups: handlers.groups ?? [],
        pinned: [],
        ...(typeof handlers.runningSubagents === "number"
          ? { running_subagents: handlers.runningSubagents }
          : {}),
      };
    }
    if (method === "workspace/list") {
      return { workspaces: handlers.workspaces ?? [] };
    }
    if (method === "model/list") {
      if (handlers.modelListError !== undefined) {
        throw new Error(handlers.modelListError);
      }
      return { models: handlers.models ?? [] };
    }
    return {};
  });
  return {
    request,
    dispose: vi.fn(),
  } as unknown as RpcClient & {
    request: ReturnType<typeof vi.fn>;
    dispose: ReturnType<typeof vi.fn>;
  };
}

function harness(
  options: {
    /** 起始活动槽位（默认本机）；非本机时自动为该槽位登记一条客户端。 */
    initialActiveSlot?: Slot;
    /** 本机槽位 `thread/listAll` 返回的分组（默认 `groupFor("/local")`）。 */
    localGroups?: Group[];
    /** 热会话集合（`useSlotSwitching` 的 `warm` 依赖）。 */
    warm?: { current: Set<string> };
  } = {},
) {
  const startSlot = options.initialActiveSlot ?? LOCAL_SLOT;
  const localClient = makeClient({
    groups: options.localGroups ?? [groupFor("/local")],
    workspaces: [{ path: "/local", exists: true }],
    runningSubagents: 3,
  });
  const registry = new ClientRegistry<RpcClient>();
  registry.put(LOCAL_SLOT, localClient);
  if (startSlot !== LOCAL_SLOT) {
    registry.put(
      startSlot,
      makeClient({
        groups: [groupFor(`/${startSlot}`)],
        workspaces: [{ path: `/${startSlot}`, exists: true }],
      }),
    );
  }
  registry.setActive(startSlot);
  const activeSlotRef = { current: startSlot as Slot };
  const clientRef = { current: registry.current() ?? null };
  const registryRef = { current: registry };
  const slotThreadMemory = { current: new Map<Slot, string | null>() };
  const switchRunRef = { current: 0 };
  const handshakeRef = { current: vi.fn(async (_client: RpcClient) => {}) };
  const syncActiveClientRef = {
    current: () => {
      registry.setActive(activeSlotRef.current);
      clientRef.current = registry.current() ?? null;
    },
  };
  const residencyRef = { current: new TranscriptResidencyTracker() };
  const evictedTranscripts = { current: new Set<string>() };
  const pendingApprovalsRef = { current: {} as Record<Slot, ApprovalRequest[]> };
  const store = new ThreadStore();
  const railStore = new SubagentRailStore();
  const onLeaveSlot = vi.fn();
  const setCurrentError = vi.fn();
  const setRemoteNeedsModels = vi.fn();
  // 真行为：应用 updater 并把结果写回 ref（生产里是 useState + ref 同步）。
  const setPendingApprovalsBySlot = vi.fn(
    (
      updater: (
        prev: Record<Slot, ApprovalRequest[]>,
      ) => Record<Slot, ApprovalRequest[]>,
    ) => {
      pendingApprovalsRef.current = updater(pendingApprovalsRef.current);
    },
  );
  const setActiveSlotLog: Slot[] = [];

  const connectSlotRef = {
    current: (slot: Slot): RpcClient => {
      const client = makeClient({
        groups: [groupFor(`/${slot}`)],
        workspaces: [{ path: `/${slot}`, exists: true }],
        runningSubagents: 7,
      });
      registry.put(slot, client);
      return client;
    },
  };

  const hook = renderHook(() => {
    const [activeSlot, setActiveSlotState] = useState<Slot>(startSlot);
    const sess = useSessionState({
      rpc: () => clientRef.current,
      store,
      setCurrentError: () => {},
      railStore,
      initialListCache: null,
      pairingVersion: 0,
      activeSlot,
      activeSlotRef,
      getClient: (slot) => registryRef.current.get(slot) ?? null,
    });
    const api = useSlotSwitching({
      activeSlotRef,
      setActiveSlot: (next) => {
        setActiveSlotLog.push(next);
        activeSlotRef.current = next;
        setActiveSlotState(next);
      },
      slotThreadMemory,
      switchRunRef,
      registryRef,
      connectSlotRef,
      handshakeRef,
      syncActiveClientRef,
      sess,
      store,
      residencyRef,
      evictedTranscripts,
      pendingApprovalsRef,
      setPendingApprovalsBySlot,
      setRemoteNeedsModels,
      setCurrentError,
      onLeaveSlot,
      warm: options.warm,
    });
    return { sess, api, activeSlot };
  });

  return {
    result: hook.result,
    localClient: localClient as unknown as {
      request: ReturnType<typeof vi.fn>;
      dispose: ReturnType<typeof vi.fn>;
    },
    registry,
    activeSlotRef,
    clientRef,
    registryRef,
    connectSlotRef,
    handshakeRef,
    slotThreadMemory,
    residencyRef,
    evictedTranscripts,
    onLeaveSlot,
    setCurrentError,
    setRemoteNeedsModels,
    pendingApprovalsRef,
    setPendingApprovalsBySlot,
    store,
    setActiveSlotLog,
  };
}

afterEach(() => {
  cleanup();
});

beforeEach(() => {
  invokeSpy.mockReset();
  invokeSpy.mockResolvedValue(undefined);
});

describe("useSlotSwitching ensureSlotConnected", () => {
  it("connects a remote slot, handshakes, refreshes only that slot, and keeps local groups", async () => {
    const h = harness();
    // 本机槽位先有列表。
    await act(async () => {
      await h.result.current.sess.refreshThreads();
    });
    expect(h.result.current.sess.groups).toEqual([groupFor("/local")]);
    const localGroupsBefore = h.result.current.sess.groupsBySlot[LOCAL_SLOT];
    h.localClient.request.mockClear();

    const remote = makeClient({
      groups: [groupFor("/gpu")],
      workspaces: [{ path: "/gpu", exists: true }],
      runningSubagents: 7,
    });
    h.connectSlotRef.current = (slot: Slot) => {
      h.registry.put(slot, remote);
      return remote;
    };

    let client: RpcClient | null = null;
    await act(async () => {
      client = await h.result.current.api.ensureSlotConnected("gpu");
    });

    expect(invokeSpy).toHaveBeenCalledWith("remote_connect", { serverId: "gpu" });
    expect(client).toBe(remote);
    expect(h.handshakeRef.current).toHaveBeenCalledWith(remote);
    expect(remote.request).toHaveBeenCalledWith("thread/listAll", {});
    expect(remote.request).toHaveBeenCalledWith("workspace/list", {});
    // 只刷新 gpu：本机客户端没有因为这次按需建连收到任何请求。
    expect(h.localClient.request).not.toHaveBeenCalled();
    // 本机 groupsBySlot 原样保留，gpu 槽位拿到自己的列表。
    expect(h.result.current.sess.groupsBySlot[LOCAL_SLOT]).toBe(localGroupsBefore);
    expect(h.result.current.sess.groupsBySlot[LOCAL_SLOT]).toEqual([
      groupFor("/local"),
    ]);
    expect(h.result.current.sess.groupsBySlot["gpu"]).toEqual([groupFor("/gpu")]);
    expect(h.result.current.sess.remoteWorkspacesBySlot["gpu"]).toEqual([
      { path: "/gpu", exists: true },
    ]);
    // 非活动槽位刷新不污染活动视图的 subagent 计数。
    expect(h.result.current.sess.runningSubagents).toBe(3);
    expect(h.activeSlotRef.current).toBe(LOCAL_SLOT);
  });

  it("is idempotent: an existing client is returned without a second remote_connect", async () => {
    const h = harness();
    const remote = makeClient();
    h.registry.put("gpu", remote);

    let client: RpcClient | null = null;
    await act(async () => {
      client = await h.result.current.api.ensureSlotConnected("gpu");
    });
    expect(client).toBe(remote);
    expect(invokeSpy).not.toHaveBeenCalled();
    expect(h.handshakeRef.current).not.toHaveBeenCalled();
    expect(remote.request).not.toHaveBeenCalled();
  });

  it("dedupes concurrent ensureSlotConnected calls for the same slot", async () => {
    const h = harness();
    let release!: () => void;
    const gate = new Promise<void>((resolve) => {
      release = resolve;
    });
    const remote = makeClient({
      groups: [groupFor("/gpu")],
      workspaces: [{ path: "/gpu", exists: true }],
    });
    const connectSpy = vi.fn((slot: Slot) => {
      h.registry.put(slot, remote);
      return remote;
    });
    h.connectSlotRef.current = connectSpy;
    invokeSpy.mockImplementation(async () => gate);

    let p1!: Promise<RpcClient | null>;
    let p2!: Promise<RpcClient | null>;
    act(() => {
      p1 = h.result.current.api.ensureSlotConnected("gpu");
      p2 = h.result.current.api.ensureSlotConnected("gpu");
    });
    expect(p1).toBe(p2);
    await act(async () => {
      release();
      await Promise.all([p1, p2]);
    });
    expect(invokeSpy).toHaveBeenCalledTimes(1);
    expect(connectSpy).toHaveBeenCalledTimes(1);
  });

  it("surfaces errors without throwing or changing the active slot", async () => {
    const h = harness();
    invokeSpy.mockRejectedValueOnce(new Error("ssh refused"));
    let client: RpcClient | null = null;
    await act(async () => {
      client = await h.result.current.api.ensureSlotConnected("gpu");
    });
    expect(client).toBeNull();
    expect(h.setCurrentError).toHaveBeenCalledWith("ssh refused");
    expect(h.activeSlotRef.current).toBe(LOCAL_SLOT);
  });
});

describe("useSlotSwitching focusSlot", () => {
  it("aligns activeSlotRef/registry/clientRef without clearing groupsBySlot or selection", async () => {
    const h = harness();
    const remote = makeClient({
      groups: [groupFor("/gpu")],
      workspaces: [{ path: "/gpu", exists: true }],
    });
    h.registry.put("gpu", remote);
    await act(async () => {
      await h.result.current.sess.refreshThreads();
      await h.result.current.sess.refreshThreads("gpu");
    });
    h.store.select("local-t1");
    act(() => {
      h.result.current.sess.setCurrentId("local-t1");
    });
    h.residencyRef.current.clear();
    h.evictedTranscripts.current.add("stale");

    act(() => {
      h.result.current.api.focusSlot("gpu");
    });

    expect(h.activeSlotRef.current).toBe("gpu");
    expect(h.registry.active()).toBe("gpu");
    expect(h.clientRef.current).toBe(remote);
    // 侧栏列表两种槽位都在：focusSlot 不清 groupsBySlot。
    expect(h.result.current.sess.groupsBySlot["gpu"]).toEqual([groupFor("/gpu")]);
    expect(h.result.current.sess.groupsBySlot[LOCAL_SLOT]).toEqual([
      groupFor("/local"),
    ]);
    // 不恢复/改动选中项：仍停在原来的会话上。
    expect(h.store.currentId).toBe("local-t1");
    expect(h.result.current.sess.currentId).toBe("local-t1");
    // 只清正文驻留与回收标记；旧槽位当前会话记进记忆。
    expect(h.evictedTranscripts.current.size).toBe(0);
    expect(h.slotThreadMemory.current.get(LOCAL_SLOT)).toBe("local-t1");
    expect(h.onLeaveSlot).toHaveBeenCalledTimes(1);
    expect(h.result.current.sess.runningSubagents).toBe(0);
  });

  it("is a no-op when focusing the already active slot", () => {
    const h = harness();
    act(() => {
      h.result.current.api.focusSlot(LOCAL_SLOT);
    });
    expect(h.onLeaveSlot).not.toHaveBeenCalled();
    expect(h.setActiveSlotLog).toEqual([]);
  });

  it("clears stale remoteNeedsModels when focusing the local slot", () => {
    const h = harness();
    h.registry.put("gpu", makeClient());
    act(() => {
      h.result.current.api.focusSlot("gpu");
    });
    h.setRemoteNeedsModels.mockClear();
    act(() => {
      h.result.current.api.focusSlot(LOCAL_SLOT);
    });
    expect(h.setRemoteNeedsModels).toHaveBeenCalledWith(false);
  });

  it("pops the queued background approval for a remote slot when focusing it", () => {
    const h = harness();
    h.registry.put("gpu", makeClient({ models: [{ id: "m" }] }));
    const head = {
      id: "ap-head",
      params: {
        thread_id: "t-gpu",
        turn_id: "turn-1",
        request_id: 1,
        tool_name: "bash",
        tool_input: { command: "ls" },
        prefix_suggestion: null,
        kind: "Normal",
      },
    } as ApprovalRequest;
    const tail = { ...head, id: "ap-tail" } as ApprovalRequest;
    h.pendingApprovalsRef.current = { gpu: [head, tail] };

    act(() => {
      h.result.current.api.focusSlot("gpu");
    });

    // 队首弹进正文区的审批槽，队列里只剩其余条目（红点按剩余条数决定）。
    expect(h.store.peek("t-gpu")?.approval).toEqual(head);
    expect(h.pendingApprovalsRef.current.gpu).toEqual([tail]);
  });

  it("clears the pending approval queue entry when it held only the popped request", () => {
    const h = harness();
    h.registry.put("gpu", makeClient({ models: [{ id: "m" }] }));
    const only = {
      id: "ap-only",
      params: {
        thread_id: "t-gpu",
        turn_id: "turn-1",
        request_id: 1,
        tool_name: "bash",
        tool_input: {},
        prefix_suggestion: null,
        kind: "Normal",
      },
    } as ApprovalRequest;
    h.pendingApprovalsRef.current = { gpu: [only] };

    act(() => {
      h.result.current.api.focusSlot("gpu");
    });

    expect(h.store.peek("t-gpu")?.approval).toEqual(only);
    expect(h.pendingApprovalsRef.current.gpu).toBeUndefined();
  });

  it("sets remoteNeedsModels when focusing a connected remote with an empty model list", async () => {
    const h = harness();
    h.registry.put("gpu", makeClient({ models: [] }));

    act(() => {
      h.result.current.api.focusSlot("gpu");
    });

    await waitFor(() => expect(h.setRemoteNeedsModels).toHaveBeenCalledWith(true));
  });

  it("sets remoteNeedsModels when focusing a remote whose model/list fails with -32027", async () => {
    const h = harness();
    h.registry.put(
      "gpu",
      makeClient({ modelListError: "rpc error -32027: model_not_configured" }),
    );

    act(() => {
      h.result.current.api.focusSlot("gpu");
    });

    await waitFor(() => expect(h.setRemoteNeedsModels).toHaveBeenCalledWith(true));
  });

  it("keeps remoteNeedsModels false when focusing a remote with configured models", async () => {
    const h = harness();
    h.registry.put("gpu", makeClient({ models: [{ id: "m" }] }));

    act(() => {
      h.result.current.api.focusSlot("gpu");
    });

    await waitFor(() => expect(h.setRemoteNeedsModels).toHaveBeenCalledWith(false));
    expect(h.setRemoteNeedsModels).not.toHaveBeenCalledWith(true);
  });

  it("clears remoteNeedsModels when focusing away from an empty-model server to one with models", async () => {
    const h = harness();
    h.registry.put("gpu", makeClient({ models: [] }));
    h.registry.put("gpu2", makeClient({ models: [{ id: "m" }] }));

    act(() => {
      h.result.current.api.focusSlot("gpu");
    });
    await waitFor(() => expect(h.setRemoteNeedsModels).toHaveBeenCalledWith(true));

    h.setRemoteNeedsModels.mockClear();
    act(() => {
      h.result.current.api.focusSlot("gpu2");
    });

    await waitFor(() => expect(h.setRemoteNeedsModels).toHaveBeenCalledWith(false));
    expect(h.setRemoteNeedsModels).not.toHaveBeenCalledWith(true);
  });

  it("ignores a stale model probe after the user focused another slot", async () => {
    const h = harness();
    let release!: (value: { models: unknown[] }) => void;
    const gate = new Promise<{ models: unknown[] }>((resolve) => {
      release = resolve;
    });
    const slow = makeClient();
    slow.request.mockImplementation(async (method: string) => {
      if (method === "model/list") return gate;
      return {};
    });
    h.registry.put("gpu", slow);
    h.registry.put("gpu2", makeClient({ models: [{ id: "m" }] }));

    act(() => {
      h.result.current.api.focusSlot("gpu");
    });
    act(() => {
      h.result.current.api.focusSlot("gpu2");
    });
    h.setRemoteNeedsModels.mockClear();
    await act(async () => {
      release({ models: [] });
      await gate;
    });

    expect(h.setRemoteNeedsModels).not.toHaveBeenCalledWith(true);
  });

  it("focusSlot forgets stale live running status, clears warm, synchronously seeds cached slot groups, and refreshes", async () => {
    const warm = { current: new Set<string>(["t1"]) };
    const h = harness({
      warm,
      initialActiveSlot: "remote-1",
      localGroups: [idleLocalGroup()],
    });
    h.store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "turn-1" },
    });
    expect(h.store.peek("t1")?.status).toBe("running");
    expect(h.store.peek("t1")?.session.turnActive).toBe(true);

    // 用户已在远端槽位：本机槽位在后台拉到最新的 `idle` 快照。非活动槽位只写
    // 自己的列表缓存、不 seed store，所以此刻 store 里仍是陈旧的 live `running`。
    await act(async () => {
      await h.result.current.sess.refreshThreads(LOCAL_SLOT);
    });
    expect(h.store.peek("t1")?.status).toBe("running");
    h.localClient.request.mockClear();

    act(() => {
      h.result.current.api.focusSlot(LOCAL_SLOT);
    });

    // 同步断言：`App.tsx` 紧随 `focusSlot` 同步调用 `selectThreadBase`，它必须
    // 立刻看到权威状态（`idle` / `turnActive = false`），而不是陈旧的 `running`。
    expect(warm.current.has("t1")).toBe(false);
    expect(h.store.peek("t1")?.status).toBe("idle");
    expect(h.store.peek("t1")?.session.turnActive).toBe(false);
    // 异步兜底：仍要为目标槽位拉一次列表，覆盖切回瞬间后台刷新未完成的窗口。
    expect(h.localClient.request).toHaveBeenCalledWith(
      "thread/listAll",
      expect.anything(),
    );
  });
});

describe("useSlotSwitching ensureSlotConnected", () => {
  it("probes model/list after connecting the active remote slot with empty models", async () => {
    const h = harness();
    const remote = makeClient({
      groups: [groupFor("/gpu")],
      workspaces: [{ path: "/gpu", exists: true }],
      models: [],
    });
    h.connectSlotRef.current = (slot: Slot) => {
      h.registry.put(slot, remote);
      return remote;
    };
    // 焦点先对齐到远端（活动槽位），之后由按需建连完成握手。
    act(() => {
      h.result.current.api.focusSlot("gpu");
    });
    expect(h.setRemoteNeedsModels).toHaveBeenCalledWith(false);

    await act(async () => {
      await h.result.current.api.ensureSlotConnected("gpu");
    });

    await waitFor(() => expect(h.setRemoteNeedsModels).toHaveBeenCalledWith(true));
  });
});

describe("useSlotSwitching switchSlot", () => {
  it("reuses a client created while remote_connect was in flight", async () => {
    const h = harness();
    let release!: () => void;
    invokeSpy.mockImplementation(
      () =>
        new Promise<void>((resolve) => {
          release = resolve;
        }),
    );
    const existing = makeClient({
      groups: [groupFor("/gpu")],
      workspaces: [{ path: "/gpu", exists: true }],
    });
    let pending!: Promise<void>;
    act(() => {
      pending = h.result.current.api.switchSlot("gpu");
    });
    await waitFor(() =>
      expect(invokeSpy).toHaveBeenCalledWith("remote_connect", { serverId: "gpu" }),
    );
    // Another path (e.g. ensureSlotConnected) registers the slot's client while
    // this switch is still waiting on the SSH channel.
    h.registry.put("gpu", existing);
    const connectSpy = vi.fn(() => {
      throw new Error("duplicate client construction");
    });
    h.connectSlotRef.current = connectSpy;

    await act(async () => {
      release();
      await pending;
    });

    expect(connectSpy).not.toHaveBeenCalled();
    expect(h.handshakeRef.current).toHaveBeenCalledWith(existing);
    expect(h.registry.get("gpu")).toBe(existing);
  });

  it("switchSlot forgets stale live running status, clears warm, and still pops the target slot's pending approval", async () => {
    const warm = { current: new Set<string>(["t1"]) };
    const h = harness({
      warm,
      initialActiveSlot: "remote-1",
      localGroups: [idleLocalGroup()],
    });
    h.store.applyNotification({
      method: "turn/started",
      params: { thread_id: "t1", turn_id: "turn-1" },
    });
    expect(h.store.peek("t1")?.status).toBe("running");
    expect(h.store.peek("t1")?.session.turnActive).toBe(true);

    // 本机槽位在后台已缓存最新的 `idle` 快照（非活动槽位不 seed store）。
    await act(async () => {
      await h.result.current.sess.refreshThreads(LOCAL_SLOT);
    });
    expect(h.store.peek("t1")?.status).toBe("running");

    // 后台排队收到一条审批：`forgetPushStatuses` 会清掉视图上的审批框，所以它
    // 必须在之后被重新弹出，绝不能因为清理而丢失。
    const approval = {
      id: "ap-local",
      params: {
        thread_id: "t1",
        turn_id: "turn-1",
        request_id: 1,
        tool_name: "bash",
        tool_input: { command: "ls" },
        prefix_suggestion: null,
        kind: "Normal",
      },
    } as ApprovalRequest;
    h.pendingApprovalsRef.current = { [LOCAL_SLOT]: [approval] };

    await act(async () => {
      await h.result.current.api.switchSlot(LOCAL_SLOT);
    });

    expect(warm.current.has("t1")).toBe(false);
    expect(h.store.peek("t1")?.status).toBe("idle");
    expect(h.store.peek("t1")?.session.turnActive).toBe(false);
    expect(h.store.peek("t1")?.approval).toEqual(approval);
  });
});
