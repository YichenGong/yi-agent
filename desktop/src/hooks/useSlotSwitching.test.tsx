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

function makeClient(
  handlers: {
    groups?: Group[];
    workspaces?: { path: string; exists: boolean }[];
    runningSubagents?: number;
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

function harness() {
  const localClient = makeClient({
    groups: [groupFor("/local")],
    workspaces: [{ path: "/local", exists: true }],
    runningSubagents: 3,
  });
  const registry = new ClientRegistry<RpcClient>();
  registry.put(LOCAL_SLOT, localClient);
  const activeSlotRef = { current: LOCAL_SLOT as Slot };
  const clientRef = { current: localClient as RpcClient | null };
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
  const setPendingApprovalsBySlot = vi.fn();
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
    const [activeSlot, setActiveSlotState] = useState<Slot>(LOCAL_SLOT);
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
});
