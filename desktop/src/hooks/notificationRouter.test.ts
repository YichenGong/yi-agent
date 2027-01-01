/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";

import {
  COALESCIBLE_METHODS,
  NotificationCoalescer,
  createNotificationRouter,
  defaultFlushScheduler,
  type FlushScheduler,
} from "./notificationRouter";
import { createSubagentTraceController } from "./useSubagentTrace";
import { InferenceTelemetryStore } from "../lib/inferenceTelemetry";
import { SubagentRailStore } from "../lib/subagents";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import { ThreadStore } from "../lib/threadStore";
import type { RpcClient } from "../lib/rpc";
import type { ApprovalRequest, ThreadSummary, WorkspaceGroup } from "../lib/protocol";
import type { Notification } from "../lib/generated/Notification";

/**
 * 路由层只负责一件事：**把帧连同送它来的那条连接一起交给控制器**。
 *
 * 归属核对本身在控制器里（它才知道订阅是谁开的）。这里要钉的是接线错误——
 * 传错 client、传错 slot、或者干脆沿用「当前打开的任务」那套 React 影子。
 * 那类错误在控制器单测里永远看不见，因为它们看起来只是「一帧合法输入」。
 */
const target = {
  slot: LOCAL_SLOT,
  serverBindingGeneration: 0,
  threadId: "t1",
  taskId: "task-1",
};

/**
 * 最小假 store：`exited` 路径除 applyNotification 外还会调
 * `ids` / `peek` / `markThreadsInterrupted` / `mutateSession` / `forgetPushStatuses`。
 * 与具体断言无关的用例用默认 no-op，不关心这些副作用。
 */
function storeStub(overrides: Record<string, unknown> = {}) {
  return {
    applyNotification: vi.fn(() => false),
    batch: <T,>(fn: () => T): T => fn(),
    ids: () => [] as string[],
    peek: () => undefined,
    markThreadsInterrupted: () => {},
    mutateSession: () => {},
    forgetPushStatuses: () => {},
    ...overrides,
  };
}

function harness(options: { activeSlot?: Slot } = {}) {
  const activeSlot = options.activeSlot ?? LOCAL_SLOT;
  const trace = createSubagentTraceController();
  // 列表刷新的次数是这两个用例唯一要断言的副作用；默认空实现会让断言无从写起。
  const refreshThreads = vi.fn();
  const railStore = new SubagentRailStore();
  const handlers = {
    notification: null as null | ((n: unknown) => void),
    status: null as null | ((s: unknown) => void),
  };
  // 一个客户端对象同时扮演两个角色：路由器挂回调的那条连接，也是控制器认识的
  // 那个来源。真实代码里这就是同一个 `RpcClient` 实例，测试里必须同样只用一个，
  // 否则归属判据永远对不上（那正是这类接线错误最典型的形态）。
  const client = {
    request: vi.fn().mockResolvedValue({ rows: [], highWaterId: 0 }),
    onNotification: (cb: (n: unknown) => void) => {
      handlers.notification = cb;
      return () => {};
    },
    onApproval: () => () => {},
    onStatus: (cb: (s: unknown) => void) => {
      handlers.status = cb;
      return () => {};
    },
  };
  const connection = {
    slot: activeSlot,
    serverBindingGeneration: 0,
    connectionGeneration: 1,
    client: client as never,
  };
  trace.setConnection(connection);
  trace.setConnectionReady(connection, true);
  const sess = {
    groupsRef: { current: [] as WorkspaceGroup[] },
    pinnedRef: { current: [] as ThreadSummary[] },
    groupsBySlotRef: {
      current: {} as Record<Slot, WorkspaceGroup[] | undefined>,
    },
    pinnedBySlotRef: {
      current: {} as Record<Slot, ThreadSummary[] | undefined>,
    },
    currentIdRef: { current: "t1" },
    refreshThreads,
    setRunningSubagents: vi.fn(),
  };
  const activeSlotRef = { current: activeSlot };
  const store = storeStub();
  const router = createNotificationRouter({
    activeSlotRef,
    sess: sess as never,
    prefs: { repairingRef: { current: false }, repairDismissedRef: { current: false } } as never,
    proc: {} as never,
    railStore,
    // 假 store 也要有 applyNotification：`thread/started`、`thread/status/updated`
    // 这类帧在刷新列表之后会继续交给它落笔（不提前 return），缺这个方法会直接 TypeError。
    store: store as never,
    subWindow: { current: {} } as never,
    toppedUp: { current: new Set<string>() },
    warm: { current: new Set<string>() },
    setStatus: () => {},
    setTagOverrides: () => {},
    markThreadRead: () => {},
    schedulePersist: () => {},
    selectThread: async () => "unknown" as const,
    notifySyncActivity: () => {},
    disposed: false,
    scheduleReconnect: () => {},
    acceptSideNotification: () => {},
    trace,
    setListSynced: () => {},
  });

  // 把 router 挂到那条客户端上，并取出它注册的回调。
  router(client as unknown as RpcClient, activeSlot);

  return {
    trace,
    railStore,
    handlers,
    connection,
    client,
    router,
    refreshThreads,
    sess,
    store,
    activeSlotRef,
  };
}

/** 等 watch 落定：帧只在订阅进入 ready 之后才会被接受。 */
async function ready(trace: ReturnType<typeof createSubagentTraceController>) {
  for (let i = 0; i < 20; i += 1) {
    if (trace.getSnapshot().subscription.phase === "ready") return;
    await Promise.resolve();
    await new Promise((resolve) => setTimeout(resolve, 0));
  }
  throw new Error("subscription never became ready");
}

describe("通知路由与轨迹控制器的接线", () => {
  it("轨迹帧带着来源交给控制器，落进当前任务", async () => {
    const { trace, handlers } = harness();
    trace.open(target);
    await ready(trace);

    handlers.notification!({
      method: "agent/trace/event",
      params: {
        threadId: "t1",
        taskId: "task-1",
        row: {
          eventId: 1,
          taskId: "task-1",
          kind: "assistant_text",
          payloadJson: JSON.stringify({ type: "assistant_text", text: "进展" }),
        },
      },
    });

    expect(trace.getSnapshot().subscription.rows).toHaveLength(1);
  });

  it("未登记来源的连接送来的帧被丢弃", async () => {
    const { trace, router } = harness();
    trace.open(target);
    await ready(trace);
    const before = trace.getSnapshot().subscription.rows.length;

    // 另一条从未登记过的连接：它自己的通知回调送来的帧必须被丢弃。
    const outsider = { onNotification: null as null | ((n: unknown) => void) };
    const other = {
      request: () => Promise.resolve({}),
      onNotification: (cb: (n: unknown) => void) => {
        outsider.onNotification = cb;
        return () => {};
      },
      onApproval: () => () => {},
      onStatus: () => () => {},
    };
    router(other as unknown as RpcClient, LOCAL_SLOT);
    outsider.onNotification!({
      method: "agent/trace/event",
      params: {
        threadId: "t1",
        taskId: "task-1",
        row: {
          eventId: 9,
          taskId: "task-1",
          kind: "assistant_text",
          payloadJson: JSON.stringify({ type: "assistant_text", text: "别人的帧" }),
        },
      },
    });

    expect(trace.getSnapshot().subscription.rows).toHaveLength(before);
  });

  it("children 更新把最新状态同步给打开的任务", async () => {
    const { trace, railStore, handlers } = harness();
    trace.open(target);
    await ready(trace);

    handlers.notification!({
      method: "agent/children/updated",
      params: {
        threadId: "t1",
        children: [
          {
            taskId: "task-1",
            state: "failed",
            objective: "整理日志",
            lastStep: null,
            parentTaskId: null,
          },
        ],
      },
    });

    // 行列表与动作记录里的终态一致：控制器据此关掉停止入口。
    expect(railStore.get("t1")[0].finished).toBe(true);
  });

  /**
   * 任何端发起 `turn/start` 或看板驱动轮启动时，服务端都会经 `Delivery::List`
   * 全端推 `thread/status/updated(running)`。旧条件要求「该 thread 还不在列表里」，
   * 于是已知会话起轮时不重拉——顺序滞后到 turn/completed。
   */
  it("re-lists threads when a known thread starts running", () => {
    const { handlers, sess } = harness();
    sess.groupsRef.current = [
      { workspace: "/w", exists: true, threads: [{ thread_id: "t1" } as never] },
    ];

    handlers.notification!({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "running" },
    });

    expect(sess.refreshThreads).toHaveBeenCalled();
  });

  it("updates runningSubagents on agent/runningCount/updated", () => {
    const { handlers, sess } = harness();

    handlers.notification!({
      method: "agent/runningCount/updated",
      params: { count: 4 },
    });

    expect(sess.setRunningSubagents).toHaveBeenCalledWith(4);
  });
});

describe("列表结构变更的通知路由", () => {
  it("refreshes thread list on thread/listChanged", async () => {
    // 另一台设备删除/分叉/置顶后，本端只有靠这条帧才可能知道列表变了。
    const { handlers, refreshThreads } = harness();

    handlers.notification!({ method: "thread/listChanged", params: {} });

    expect(refreshThreads).toHaveBeenCalledTimes(1);
  });

  it("refreshes the source slot's list for an inactive slot without touching the active view", () => {
    const { router, client, handlers, sess, store } = harness();
    // 同一 client 以另一槽位身份接入：活动槽位仍是 local。
    router(client as unknown as RpcClient, "gpu");

    handlers.notification!({ method: "thread/listChanged", params: {} });

    expect(sess.refreshThreads).toHaveBeenCalledWith("gpu");
    expect(store.applyNotification).not.toHaveBeenCalled();
  });

  it("refreshes the source slot's list on thread/groupsChanged for an inactive slot", () => {
    const { router, client, handlers, sess, store } = harness();
    router(client as unknown as RpcClient, "gpu");

    handlers.notification!({ method: "thread/groupsChanged", params: { workspace: "/w" } });

    expect(sess.refreshThreads).toHaveBeenCalledWith("gpu");
    expect(store.applyNotification).not.toHaveBeenCalled();
  });

  it("refreshes thread list on thread/started for an unknown thread", async () => {
    // `thread/start` 只广播 `thread/started`（列表层恒推）。帧里若有本端从未
    // 见过的会话，说明另一台设备刚建了会话——必须重拉列表，否则手机侧栏要等到
    // 那条会话跑完一轮（`turn/completed`）才可能出现。
    const { handlers, refreshThreads } = harness();

    handlers.notification!({
      method: "thread/started",
      params: { thread_id: "t-new", cwd: "/p", model: "m" },
    });

    expect(refreshThreads).toHaveBeenCalledTimes(1);
  });

  it("does not refresh thread list on thread/started when the thread is already known", async () => {
    // `thread/resume` 会重新广播 `thread/started`，本端自己新建的会话也在列表里。
    // 已知会话不该再触发一次 `thread/listAll`——那会让每次切回会话都白拉一份列表。
    const { handlers, refreshThreads, sess } = harness();
    sess.groupsRef.current = [
      { cwd: "/p", threads: [{ thread_id: "t-known", title: "known" }] },
    ] as never;

    handlers.notification!({
      method: "thread/started",
      params: { thread_id: "t-known", cwd: "/p", model: "m" },
    });

    expect(refreshThreads).not.toHaveBeenCalled();
  });

  it("does not refresh thread list on thread/started for a thread that is pinned", async () => {
    // 置顶区是列表之外的第二个归属地：会话只出现在 pinned 里时同样算「已知」。
    const { handlers, refreshThreads, sess } = harness();
    sess.pinnedRef.current = [{ thread_id: "t-pinned" }] as never;

    handlers.notification!({
      method: "thread/started",
      params: { thread_id: "t-pinned", cwd: "/p", model: "m" },
    });

    expect(refreshThreads).not.toHaveBeenCalled();
  });
});

describe("非活动槽位通知按来源槽位刷新列表", () => {
  it("refreshes the source slot on thread/status/updated(running) for an inactive slot", () => {
    const { router, client, handlers, sess, store } = harness();
    // 活动槽位仍是 local，通知来自另一台服务器 srv-1。
    router(client as unknown as RpcClient, "srv-1");

    handlers.notification!({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "running" },
    });

    expect(sess.refreshThreads).toHaveBeenCalledTimes(1);
    expect(sess.refreshThreads).toHaveBeenCalledWith("srv-1");
    expect(store.applyNotification).not.toHaveBeenCalled();
  });

  it("refreshes the source slot on thread/status/updated(idle) and awaiting_approval for an inactive slot", () => {
    // 服务端真正翻回 idle / 进入待审批的帧就是这两条。旧条件只在 `running`
    // 上刷新，非活动槽位的列表快照便会永远停在 running。
    const { router, client, handlers, sess, store } = harness();
    router(client as unknown as RpcClient, "srv-1");

    handlers.notification!({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "idle" },
    });
    handlers.notification!({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "awaiting_approval" },
    });

    expect(sess.refreshThreads).toHaveBeenCalledTimes(2);
    expect(sess.refreshThreads).toHaveBeenNthCalledWith(1, "srv-1");
    expect(sess.refreshThreads).toHaveBeenNthCalledWith(2, "srv-1");
    expect(store.applyNotification).not.toHaveBeenCalled();
  });

  it("refreshes the source slot on thread/started for an unknown thread", () => {
    const { router, client, handlers, sess, store } = harness();
    router(client as unknown as RpcClient, "srv-1");
    sess.groupsBySlotRef.current["srv-1"] = [];
    sess.pinnedBySlotRef.current["srv-1"] = [];

    handlers.notification!({
      method: "thread/started",
      params: { thread_id: "remote-new", cwd: "/srv/proj", model: "m" },
    });

    expect(sess.refreshThreads).toHaveBeenCalledTimes(1);
    expect(sess.refreshThreads).toHaveBeenCalledWith("srv-1");
    expect(store.applyNotification).not.toHaveBeenCalled();
  });

  it("does not refresh the source slot on thread/started when the thread is known there", () => {
    const { router, client, handlers, sess } = harness();
    router(client as unknown as RpcClient, "srv-1");
    sess.groupsBySlotRef.current["srv-1"] = [
      {
        workspace: "/srv/proj",
        exists: true,
        threads: [{ thread_id: "remote-known" } as never],
      },
    ];
    sess.pinnedBySlotRef.current["srv-1"] = [
      { thread_id: "remote-pinned" } as never,
    ];

    handlers.notification!({
      method: "thread/started",
      params: { thread_id: "remote-known", cwd: "/srv/proj", model: "m" },
    });
    handlers.notification!({
      method: "thread/started",
      params: { thread_id: "remote-pinned", cwd: "/srv/proj", model: "m" },
    });

    expect(sess.refreshThreads).not.toHaveBeenCalled();
  });

  it("refreshes the source slot on turn/completed for an inactive slot", () => {
    const { router, client, handlers, sess, store } = harness();
    router(client as unknown as RpcClient, "srv-1");

    handlers.notification!({
      method: "turn/completed",
      params: { thread_id: "t1", turn_id: "turn-1", status: "completed" },
    });

    expect(sess.refreshThreads).toHaveBeenCalledTimes(1);
    expect(sess.refreshThreads).toHaveBeenCalledWith("srv-1");
    expect(store.applyNotification).not.toHaveBeenCalled();
  });

  it("refreshes only once per notification on the active remote slot", () => {
    const { handlers, sess } = harness({ activeSlot: "srv-1" });

    handlers.notification!({
      method: "thread/status/updated",
      params: { thread_id: "t1", status: "running" },
    });

    expect(sess.refreshThreads).toHaveBeenCalledTimes(1);
    expect(sess.refreshThreads).toHaveBeenCalledWith("srv-1");

    sess.refreshThreads.mockClear();
    handlers.notification!({
      method: "turn/completed",
      params: { thread_id: "t1", turn_id: "turn-1", status: "completed" },
    });

    expect(sess.refreshThreads).toHaveBeenCalledTimes(1);
    expect(sess.refreshThreads).toHaveBeenCalledWith("srv-1");
  });
});

describe("非活动槽位状态隔离", () => {
  it("ignores status updates and exited cleanup of an inactive slot", () => {
    const trace = createSubagentTraceController();
    const setStatus = vi.fn();
    const setListSynced = vi.fn();
    const scheduleReconnect = vi.fn();
    const forgetPushStatuses = vi.fn();
    const dispose = vi.fn();
    const warm = { current: new Set(["t-active"]) };
    const toppedUp = { current: new Set(["t-active"]) };
    let statusCb: ((s: { state: string; code?: number }) => void) | null = null;

    const client = {
      request: vi.fn().mockResolvedValue({}),
      onNotification: () => () => {},
      onApproval: () => () => {},
      onStatus: (cb: (s: { state: string; code?: number }) => void) => {
        statusCb = cb;
        return () => {};
      },
      dispose,
    };

    const router = createNotificationRouter({
      activeSlotRef: { current: LOCAL_SLOT },
      sess: {
        groupsRef: { current: [] },
        pinnedRef: { current: [] },
        currentIdRef: { current: "t-active" },
        refreshThreads: vi.fn(),
      } as never,
      prefs: {
        repairingRef: { current: false },
        repairDismissedRef: { current: false },
      } as never,
      proc: {} as never,
      railStore: new SubagentRailStore(),
      store: storeStub({ forgetPushStatuses }) as never,
      subWindow: { current: {} } as never,
      toppedUp,
      warm,
      setStatus,
      setTagOverrides: () => {},
        markThreadRead: () => {},
      schedulePersist: () => {},
      setListSynced,
      selectThread: async () => "unknown" as const,
      notifySyncActivity: () => {},
      disposed: false,
      scheduleReconnect,
      acceptSideNotification: () => {},
      trace,
    });

    router(client as unknown as RpcClient, "build-box");
    statusCb!({ state: "exited" });

    // 死掉的后台客户端本身必须 dispose，防止残留监听；但活动槽位的一切视图状态
    // （状态栏、warm、toppedUp、pushStatuses、listSynced、重连器）都不得被污染。
    expect(dispose).toHaveBeenCalledTimes(1);
    expect(setStatus).not.toHaveBeenCalled();
    expect(setListSynced).not.toHaveBeenCalled();
    expect(forgetPushStatuses).not.toHaveBeenCalled();
    expect(scheduleReconnect).not.toHaveBeenCalled();
    expect(warm.current.has("t-active")).toBe(true);
    expect(toppedUp.current.has("t-active")).toBe(true);
  });
});

/**
 * sidecar 退出（`exited`）时仍在跑的会话：新进程不会替它们收尾，必须在本地留下
 * 中断痕迹——客户端中断集合（侧栏琥珀点）+ 已打开会话的 warning 横幅。
 * 原本就 idle 的会话什么都不写。
 */
describe("sidecar exited 时写入受影响会话的中断提示", () => {
  function exitedHarness(store: ThreadStore) {
    const setStatus = vi.fn();
    const setListSynced = vi.fn();
    const scheduleReconnect = vi.fn();
    const setRunningSubagents = vi.fn();
    let statusCb: ((s: { state: string; code?: number }) => void) | null = null;
    const client = {
      request: vi.fn().mockResolvedValue({}),
      onNotification: () => () => {},
      onApproval: () => () => {},
      onStatus: (cb: (s: { state: string; code?: number }) => void) => {
        statusCb = cb;
        return () => {};
      },
      dispose: vi.fn(),
    };
    const router = createNotificationRouter({
      activeSlotRef: { current: LOCAL_SLOT },
      sess: {
        groupsRef: { current: [] },
        pinnedRef: { current: [] },
        currentIdRef: { current: "t-running" },
        refreshThreads: vi.fn(),
        setRunningSubagents,
      } as never,
      prefs: {
        repairingRef: { current: false },
        repairDismissedRef: { current: false },
      } as never,
      proc: {} as never,
      railStore: new SubagentRailStore(),
      store,
      subWindow: { current: {} } as never,
      toppedUp: { current: new Set<string>() },
      warm: { current: new Set<string>() },
      setStatus,
      setTagOverrides: () => {},
      markThreadRead: () => {},
      schedulePersist: () => {},
      setListSynced,
      selectThread: async () => "unknown" as const,
      notifySyncActivity: () => {},
      disposed: false,
      scheduleReconnect,
      acceptSideNotification: () => {},
      trace: createSubagentTraceController(),
    });
    router(client as unknown as RpcClient, LOCAL_SLOT);
    return { statusCb: () => statusCb! };
  }

  it("marks running/awaiting threads interrupted and writes sidecar_exited on opened sessions", () => {
    const store = new ThreadStore();
    store.view("t-running").status = "running";
    store.view("t-approval").status = "awaiting_approval";
    store.view("t-idle").status = "idle";
    const { statusCb } = exitedHarness(store);

    statusCb()({ state: "exited" });

    // 侧栏琥珀点：只有原本在跑/等审批的会话被记入客户端中断集合。
    expect(store.isClientInterrupted("t-running")).toBe(true);
    expect(store.isClientInterrupted("t-approval")).toBe(true);
    expect(store.isClientInterrupted("t-idle")).toBe(false);

    // 已打开会话写入本地化 warning 横幅所需的两个字段。
    expect(store.peek("t-running")!.session.lastStatus).toBe("interrupted");
    expect(store.peek("t-running")!.session.lastInterruptedReason).toBe("sidecar_exited");
    expect(store.peek("t-approval")!.session.lastStatus).toBe("interrupted");
    expect(store.peek("t-approval")!.session.lastInterruptedReason).toBe("sidecar_exited");

    // 原本 idle 的会话不写中断提示。
    expect(store.peek("t-idle")!.session.lastStatus).toBeNull();
    expect(store.peek("t-idle")!.session.lastInterruptedReason).toBeNull();
  });

  it("is a no-op on the interrupt marks when no thread was running", () => {
    const store = new ThreadStore();
    store.view("t-idle").status = "idle";
    const { statusCb } = exitedHarness(store);

    statusCb()({ state: "exited" });

    expect(store.getClientInterruptedIds().size).toBe(0);
    expect(store.peek("t-idle")!.session.lastInterruptedReason).toBeNull();
  });
});

/**
 * 远端槽位断连保护（spec §4.3）。
 *
 * 远端 `app-server` 现在是独立于 SSH 链路的常驻进程：本地链路断掉只推一帧
 * `app-server://status/<slot>` 的 `disconnected`，远端那条在跑的 turn 与挂起的
 * 审批都还在。所以断连**不能**把 `running` / `awaiting_approval` 的会话误标成
 * `interrupted (sidecar_exited)`（那是「宿主进程没了」的语义），也不能把过期的
 * 瞬态审批弹窗句柄留在界面上——离线状态下点它必然发不出去。重连后服务端重放的
 * `item/toolCall/requestApproval` 必须照常落进待审批态。
 */
describe("远端槽位断连保护", () => {
  const REMOTE: Slot = "srv-1";

  const approvalRequest = (
    id: string,
    threadId: string,
    sourceSlot?: Slot,
  ): ApprovalRequest => ({
    id,
    ...(sourceSlot !== undefined ? { sourceSlot } : {}),
    params: {
      thread_id: threadId,
      turn_id: "turn-1",
      request_id: 1,
      tool_name: "bash",
      tool_input: {},
      prefix_suggestion: null,
      kind: "Normal",
    },
  });

  /** 远端槽位是**活动**槽位：那正是 `exited` 会误标中断、审批会直接弹框的那条路径。 */
  function remoteHarness() {
    const store = new ThreadStore();
    const setStatus = vi.fn();
    const setListSynced = vi.fn();
    const scheduleReconnect = vi.fn();
    const handlers = {
      approval: null as null | ((r: ApprovalRequest) => void),
      status: null as null | ((s: { state: string; code?: number }) => void),
    };
    const client = {
      request: vi.fn().mockResolvedValue({}),
      onNotification: () => () => {},
      onApproval: (cb: (r: ApprovalRequest) => void) => {
        handlers.approval = cb;
        return () => {};
      },
      onStatus: (cb: (s: { state: string; code?: number }) => void) => {
        handlers.status = cb;
        return () => {};
      },
      dispose: vi.fn(),
    };
    const router = createNotificationRouter({
      activeSlotRef: { current: REMOTE },
      sess: {
        groupsRef: { current: [] },
        pinnedRef: { current: [] },
        groupsBySlotRef: { current: {} },
        pinnedBySlotRef: { current: {} },
        currentIdRef: { current: "t-approval" },
        refreshThreads: vi.fn(),
        setRunningSubagents: vi.fn(),
      } as never,
      prefs: {
        repairingRef: { current: false },
        repairDismissedRef: { current: false },
      } as never,
      proc: {} as never,
      railStore: new SubagentRailStore(),
      store,
      subWindow: { current: {} } as never,
      toppedUp: { current: new Set<string>() },
      warm: { current: new Set<string>() },
      setStatus,
      setTagOverrides: () => {},
      markThreadRead: () => {},
      schedulePersist: () => {},
      setListSynced,
      selectThread: async () => "unknown" as const,
      notifySyncActivity: () => {},
      disposed: false,
      scheduleReconnect,
      acceptSideNotification: () => {},
      trace: createSubagentTraceController(),
    });
    router(client as unknown as RpcClient, REMOTE);
    return { store, handlers, setListSynced, scheduleReconnect, setStatus };
  }

  it("keeps remote running/awaiting threads alive on disconnected and restores replayed approvals", () => {
    const { store, handlers } = remoteHarness();
    store.view("t-running").status = "running";
    store.view("t-approval").status = "awaiting_approval";
    store.view("t-idle").status = "idle";
    // 断连前界面上那条待审批弹窗的句柄。
    store.setApproval(approvalRequest("req-stale", "t-approval", REMOTE));
    expect(store.peek("t-approval")!.approval).not.toBeNull();

    handlers.status!({ state: "disconnected" });

    // 1. 不误标中断：远端进程还活着，任务待重连后由 `thread/listAll` 权威覆写。
    expect(store.isClientInterrupted("t-running")).toBe(false);
    expect(store.isClientInterrupted("t-approval")).toBe(false);
    expect(store.peek("t-running")!.session.lastStatus).toBeNull();
    expect(store.peek("t-running")!.session.lastInterruptedReason).toBeNull();
    expect(store.peek("t-approval")!.session.lastInterruptedReason).toBeNull();

    // 2. 线程状态原地保留（重连后由 listAll 覆写，本地不猜）。
    expect(store.peek("t-running")!.status).toBe("running");
    expect(store.peek("t-approval")!.status).toBe("awaiting_approval");

    // 3. 过期的瞬态审批弹窗句柄被清掉：离线点它只会发出一个必然失败的响应。
    expect(store.peek("t-approval")!.approval).toBeNull();

    // 4. 重连后服务端重放的 `item/toolCall/requestApproval` 照常落进待审批态。
    handlers.approval!(approvalRequest("req-replay", "t-running"));
    expect(store.peek("t-running")!.approval?.id).toBe("req-replay");
    expect(store.peek("t-running")!.approval?.sourceSlot).toBe(REMOTE);
  });

  it("only the local sidecar's exited marks threads interrupted", () => {
    const { store, handlers } = remoteHarness();
    store.view("t-running").status = "running";

    handlers.status!({ state: "exited" });

    // `exited` 的语义是「宿主进程没了，内存 agent 全没了」。远端常驻进程不随本地
    // 链路消失，把远端会话按本地 sidecar 退出处理会写下一个假的 sidecar_exited。
    expect(store.isClientInterrupted("t-running")).toBe(false);
    expect(store.peek("t-running")!.session.lastInterruptedReason).toBeNull();
  });
});

/**
 * 界面语言通知：另一台设备（或设置页自己）改了语言后，本端要跟随。
 *
 * 与主题的 `ui/settings/updated` 分开成一条独立通知：语言只经
 * `ui/settings/write` 变更、没有文件 watcher，塞进主题那条会让它语义失真。
 */
describe("ui/language/updated", () => {
  function languageHarness() {
    const handlers = {
      notification: null as null | ((n: unknown) => void),
    };
    const client = {
      request: vi.fn().mockResolvedValue({}),
      onNotification: (cb: (n: unknown) => void) => {
        handlers.notification = cb;
        return () => {};
      },
      onApproval: () => () => {},
      onStatus: () => () => {},
    };
    const prefs = {
      repairingRef: { current: false },
      repairDismissedRef: { current: false },
      languageTouchedRef: { current: false },
      confirmedLanguageRef: { current: "auto" as const },
      setLanguage: vi.fn(),
      setTheme: vi.fn(),
      setFontScale: vi.fn(),
    };
    const router = createNotificationRouter({
      activeSlotRef: { current: LOCAL_SLOT },
      sess: {
        groupsRef: { current: [] },
        pinnedRef: { current: [] },
        currentIdRef: { current: "t1" },
        refreshThreads: vi.fn(),
      } as never,
      prefs: prefs as never,
      proc: {} as never,
      railStore: new SubagentRailStore(),
      store: storeStub() as never,
      subWindow: { current: {} } as never,
      toppedUp: { current: new Set<string>() },
      warm: { current: new Set<string>() },
      setStatus: () => {},
      setTagOverrides: () => {},
        markThreadRead: () => {},
      schedulePersist: () => {},
      selectThread: async () => "unknown" as const,
      notifySyncActivity: () => {},
      disposed: false,
      scheduleReconnect: () => {},
      acceptSideNotification: () => {},
      trace: createSubagentTraceController(),
      setListSynced: () => {},
    });
    router(client as unknown as RpcClient, LOCAL_SLOT);
    return { handlers, prefs };
  }

  it("follows a language pushed by another client", () => {
    const { handlers, prefs } = languageHarness();

    handlers.notification!({
      method: "ui/language/updated",
      params: { language: "en" },
    });

    expect(prefs.setLanguage).toHaveBeenCalledWith("en");
    // 服务端推来的即权威值：记作回退基线，并标记已触碰，
    // 免得仍在途的首屏 read 用旧值覆盖回去。
    expect(prefs.confirmedLanguageRef.current).toBe("en");
    expect(prefs.languageTouchedRef.current).toBe(true);
  });

  it("normalizes an unknown pushed value to follow-system", () => {
    const { handlers, prefs } = languageHarness();

    handlers.notification!({
      method: "ui/language/updated",
      params: { language: "klingon" },
    });

    expect(prefs.setLanguage).toHaveBeenCalledWith("auto");
  });

  it("does not touch theme state", () => {
    // 两条通知各管一件事，串了就会让改语言顺带重置主题。
    const { handlers, prefs } = languageHarness();
    handlers.notification!({
      method: "ui/language/updated",
      params: { language: "en" },
    });
    expect(prefs.setTheme).not.toHaveBeenCalled();
  });
});

/**
 * 推理遥测只该吃 LLM 生成的 token。
 *
 * `item/delta` 这条帧被两种东西共用：`agentMessage` 的正文流（LLM 输出），
 * 以及 `toolCall` 的实时日志（`ToolOutputDelta`，进程 stdout，与模型解码无关）。
 * 路由层必须按「该 item 是否是活动中的 agentMessage」过滤，否则 bash 长命令
 * 的输出会把 decode 速率、波形、瀑布图全污染掉——同时它仍要进 transcript
 * store，不能因为过滤遥测把界面上的工具输出吞掉。
 */
describe("推理遥测的 item/delta 过滤", () => {
  const THREAD_ID = "t1";

  function telemetryHarness(enabledInitially = true) {
    const handlers = {
      notification: null as null | ((n: unknown) => void),
    };
    const client = {
      request: vi.fn().mockResolvedValue({}),
      onNotification: (cb: (n: unknown) => void) => {
        handlers.notification = cb;
        return () => {};
      },
      onApproval: () => () => {},
      onStatus: () => () => {},
    };
    let enabled = enabledInitially;
    // `scheduleFrame` 同步执行：`notify()` 的节流回调不必等 rAF，
    // `now` 固定一处让 live 速率可算（首帧即非 null）。
    const telemetry = new InferenceTelemetryStore({
      now: () => 1000,
      scheduleFrame: (cb) => cb(),
    });
    const onDelta = vi.spyOn(telemetry, "onDelta");
    const applyNotification = vi.fn(() => false);
    const router = createNotificationRouter({
      activeSlotRef: { current: LOCAL_SLOT },
      sess: {
        groupsRef: { current: [] },
        pinnedRef: { current: [] },
        currentIdRef: { current: THREAD_ID },
        refreshThreads: vi.fn(),
      } as never,
      prefs: {
        repairingRef: { current: false },
        repairDismissedRef: { current: false },
      } as never,
      proc: {} as never,
      railStore: new SubagentRailStore(),
      store: storeStub({ applyNotification }) as never,
      subWindow: { current: {} } as never,
      toppedUp: { current: new Set<string>() },
      warm: { current: new Set<string>() },
      setStatus: () => {},
      setTagOverrides: () => {},
      markThreadRead: () => {},
      schedulePersist: () => {},
      selectThread: async () => "unknown" as const,
      notifySyncActivity: () => {},
      disposed: false,
      scheduleReconnect: () => {},
      acceptSideNotification: () => {},
      trace: createSubagentTraceController(),
      setListSynced: () => {},
      inferenceTelemetry: { store: telemetry, enabled: () => enabled },
    });
    router(client as unknown as RpcClient, LOCAL_SLOT);
    return {
      handlers,
      telemetry,
      onDelta,
      applyNotification,
      setEnabled: (v: boolean) => {
        enabled = v;
      },
    };
  }

  const toolCallItem = (id: string) => ({
    type: "toolCall",
    id,
    call_id: `call-${id}`,
    name: "bash",
    input: {},
    status: "running",
  });
  const agentMessageItem = (id: string) => ({
    type: "agentMessage",
    id,
    text: "",
  });
  const itemStarted = (item: unknown) => ({
    method: "item/started",
    params: { thread_id: THREAD_ID, item },
  });
  const itemCompleted = (item: unknown) => ({
    method: "item/completed",
    params: { thread_id: THREAD_ID, item },
  });
  const itemDelta = (item_id: string, delta: string) => ({
    method: "item/delta",
    params: { thread_id: THREAD_ID, item_id, delta },
  });

  it("does not forward toolCall item/delta to inference telemetry", () => {
    const { handlers, telemetry, onDelta, applyNotification } = telemetryHarness();

    handlers.notification!(itemStarted(toolCallItem("item-1-1")));
    handlers.notification!(itemDelta("item-1-1", "npm install output\n"));

    expect(onDelta).not.toHaveBeenCalled();
    const snap = telemetry.snapshot(THREAD_ID);
    expect(snap.waterfall).toEqual([]);
    expect(snap.liveTokPerSec).toBeNull();
    // 工具输出仍要进 transcript store：过滤遥测不能吞掉界面内容。
    expect(applyNotification).toHaveBeenCalledWith(itemDelta("item-1-1", "npm install output\n"));
  });

  it("forwards agentMessage item/delta to inference telemetry as text", () => {
    const { handlers, telemetry, onDelta } = telemetryHarness();

    handlers.notification!(itemStarted(agentMessageItem("item-1-2")));
    handlers.notification!(itemDelta("item-1-2", "你好，世界"));

    expect(onDelta).toHaveBeenCalledWith(THREAD_ID, "text", "你好，世界");
    expect(telemetry.snapshot(THREAD_ID).waterfall.map((l) => l.text)).toEqual([
      "你好，世界",
    ]);
  });

  it("stops forwarding deltas after item/completed for that agentMessage", () => {
    const { handlers, onDelta } = telemetryHarness();

    handlers.notification!(itemStarted(agentMessageItem("item-1-2")));
    handlers.notification!(itemDelta("item-1-2", "前半段"));
    expect(onDelta).toHaveBeenCalledTimes(1);

    handlers.notification!(itemCompleted(agentMessageItem("item-1-2")));
    onDelta.mockClear();
    handlers.notification!(itemDelta("item-1-2", "迟到的一帧"));

    expect(onDelta).not.toHaveBeenCalled();
  });

  it("stops forwarding deltas after turn/completed", () => {
    const { handlers, onDelta } = telemetryHarness();

    handlers.notification!(itemStarted(agentMessageItem("item-1-2")));
    handlers.notification!(itemDelta("item-1-2", "前半段"));
    onDelta.mockClear();

    handlers.notification!({
      method: "turn/completed",
      params: { thread_id: THREAD_ID, turn_id: "turn-1", status: "completed" },
    });
    handlers.notification!(itemDelta("item-1-2", "迟到的一帧"));

    expect(onDelta).not.toHaveBeenCalled();
  });

  it("stops forwarding deltas after turn/started", () => {
    const { handlers, onDelta } = telemetryHarness();

    handlers.notification!(itemStarted(agentMessageItem("item-1-2")));
    onDelta.mockClear();

    handlers.notification!({
      method: "turn/started",
      params: { thread_id: THREAD_ID, turn_id: "turn-2" },
    });
    handlers.notification!(itemDelta("item-1-2", "上一轮的尾巴"));

    expect(onDelta).not.toHaveBeenCalled();
  });

  it("tracks lifecycle while disabled so mid-turn toggle only forwards agentMessage deltas", () => {
    const { handlers, telemetry, onDelta, setEnabled } = telemetryHarness(false);

    handlers.notification!(itemStarted(toolCallItem("item-1-1")));
    handlers.notification!(itemStarted(agentMessageItem("item-1-2")));
    expect(onDelta).not.toHaveBeenCalled();

    setEnabled(true);
    handlers.notification!(itemDelta("item-1-1", "工具日志"));
    handlers.notification!(itemDelta("item-1-2", "模型正文"));

    expect(onDelta).toHaveBeenCalledTimes(1);
    expect(onDelta).toHaveBeenCalledWith(THREAD_ID, "text", "模型正文");
    expect(telemetry.snapshot(THREAD_ID).waterfall.map((l) => l.text)).toEqual([
      "模型正文",
    ]);
  });

  it("forwards call_seq of thread/inference frames into the telemetry store", () => {
    const { handlers, telemetry, onDelta } = telemetryHarness();
    const onCallStarted = vi.spyOn(telemetry, "onCallStarted");
    const onCallCompleted = vi.spyOn(telemetry, "onCallCompleted");

    handlers.notification!({
      method: "thread/inference/started",
      params: { thread_id: THREAD_ID, call_seq: 7, model: "m", prefill_est: 500 },
    });
    expect(onCallStarted).toHaveBeenCalledWith(THREAD_ID, {
      model: "m",
      prefillEst: 500,
      callSeq: 7,
    });

    handlers.notification!({
      method: "thread/inference/decodeDelta",
      params: { thread_id: THREAD_ID, call_seq: 7, text: '{"a":1}' },
    });
    expect(onDelta).toHaveBeenCalledWith(THREAD_ID, "decode", '{"a":1}', 7);

    handlers.notification!({
      method: "thread/inference/completed",
      params: {
        thread_id: THREAD_ID,
        call_seq: 7,
        model: "m",
        output_tokens: 50,
        ttft_ms: 100,
        decode_ms: 1000,
        total_ms: 1100,
        aborted: false,
      },
    });
    expect(onCallCompleted).toHaveBeenCalledWith(
      THREAD_ID,
      expect.objectContaining({ callSeq: 7 }),
    );
  });

  it("drops decodeDelta whose call_seq does not match the active call", () => {
    const { handlers, telemetry, onDelta } = telemetryHarness();

    handlers.notification!({
      method: "thread/inference/started",
      params: { thread_id: THREAD_ID, call_seq: 2, model: "m", prefill_est: 500 },
    });
    onDelta.mockClear();
    handlers.notification!({
      method: "thread/inference/decodeDelta",
      params: { thread_id: THREAD_ID, call_seq: 1, text: '{"stale":true}' },
    });

    // 路由仍然透传（filtering 是 store 的职责），store 侧丢弃该错配帧。
    expect(onDelta).toHaveBeenCalledWith(THREAD_ID, "decode", '{"stale":true}', 1);
    expect(telemetry.snapshot(THREAD_ID).phase).toBe("prefill");
    expect(telemetry.snapshot(THREAD_ID).waterfall).toEqual([]);
  });
});

/**
 * 流式通知的保序 rAF 批处理（spec §2.2 / §3 不变量 1）。
 *
 * 单测显式注入手动调度器：`push` 只排队，直到「帧」被手动推进才批量应用。
 * 这样既能断言「一帧一次 `store.batch`」，也能断言非合批通知到达前必须先
 * 同步排空队列（FIFO，零乱序）。
 */
function manualScheduler() {
  const pending: Array<() => void> = [];
  const scheduler: FlushScheduler = (flush) => {
    pending.push(flush);
    return () => {
      const i = pending.indexOf(flush);
      if (i >= 0) pending.splice(i, 1);
    };
  };
  return {
    scheduler,
    pending,
    /** 模拟一帧到来：触发并清空当前挂起的 flush 回调。 */
    runPending: () => {
      for (const flush of pending.splice(0)) flush();
    },
  };
}

function coalesceHarness(options: {
  scheduler?: FlushScheduler;
  currentId?: string;
} = {}) {
  const store = new ThreadStore();
  const batch = vi.spyOn(store, "batch");
  const markThreadRead = vi.fn();
  const schedulePersist = vi.fn();
  const notifySyncActivity = vi.fn();
  const refreshThreads = vi.fn();
  const clientDispose = vi.fn();
  const handlers = {
    notification: null as null | ((n: Notification) => void),
    approval: null as null | ((r: ApprovalRequest) => void),
    status: null as null | ((s: { state: string; code?: number }) => void),
  };
  const client = {
    request: vi.fn().mockResolvedValue({}),
    onNotification: (cb: (n: Notification) => void) => {
      handlers.notification = cb;
      return () => {};
    },
    onApproval: (cb: (r: ApprovalRequest) => void) => {
      handlers.approval = cb;
      return () => {};
    },
    onStatus: (cb: (s: { state: string; code?: number }) => void) => {
      handlers.status = cb;
      return () => {};
    },
    dispose: clientDispose,
  };
  const router = createNotificationRouter({
    activeSlotRef: { current: LOCAL_SLOT },
    sess: {
      groupsRef: { current: [] },
      pinnedRef: { current: [] },
      currentIdRef: { current: options.currentId ?? "t1" },
      refreshThreads,
      setRunningSubagents: vi.fn(),
    } as never,
    prefs: {
      repairingRef: { current: false },
      repairDismissedRef: { current: false },
    } as never,
    proc: {} as never,
    railStore: new SubagentRailStore(),
    store,
    subWindow: { current: {} } as never,
    toppedUp: { current: new Set<string>() },
    warm: { current: new Set<string>() },
    setStatus: () => {},
    setTagOverrides: () => {},
    markThreadRead,
    schedulePersist,
    selectThread: async () => "unknown" as const,
    notifySyncActivity,
    disposed: false,
    scheduleReconnect: () => {},
    acceptSideNotification: () => {},
    trace: createSubagentTraceController(),
    setListSynced: () => {},
    flushScheduler: options.scheduler,
  });
  router(client as unknown as RpcClient, LOCAL_SLOT);
  return {
    store,
    batch,
    markThreadRead,
    schedulePersist,
    notifySyncActivity,
    refreshThreads,
    clientDispose,
    handlers,
    router,
  };
}

const delta = (itemId: string, d: string, threadId = "t1"): Notification => ({
  method: "item/delta",
  params: { thread_id: threadId, item_id: itemId, delta: d },
});

/** 记录 `store.applyNotification` 的真实调用顺序（仍调用真实实现）。 */
function recordApplyOrder(store: ThreadStore, prefix = ""): string[] {
  const order: string[] = [];
  const real = store.applyNotification.bind(store);
  vi.spyOn(store, "applyNotification").mockImplementation((n) => {
    order.push(prefix + n.method);
    return real(n);
  });
  return order;
}

describe("流式通知的保序 rAF 批处理", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("coalesces rapid item/delta notifications into a single store batch per frame", () => {
    const manual = manualScheduler();
    const h = coalesceHarness({ scheduler: manual.scheduler });

    for (let i = 0; i < 20; i += 1) {
      h.handlers.notification!(delta("a1", `d${i}|`));
    }

    // 帧触发前：全部只排入队列，不写 store、不开 batch。
    expect(manual.pending).toHaveLength(1);
    expect(h.batch).not.toHaveBeenCalled();
    expect(h.store.peek("t1")).toBeUndefined();
    // 与存储无关的同步副作用（resume 停滞检测续命）仍按到达顺序立即发生。
    expect(h.notifySyncActivity).toHaveBeenCalledTimes(20);
    expect(h.notifySyncActivity).toHaveBeenLastCalledWith("t1");

    manual.runPending();

    // 20 条 delta 合并成 1 次 store.batch，文本按到达顺序拼接完整。
    expect(h.batch).toHaveBeenCalledTimes(1);
    expect(h.store.peek("t1")!.session.items).toEqual([
      {
        type: "agentMessage",
        id: "a1",
        text: Array.from({ length: 20 }, (_, i) => `d${i}|`).join(""),
      },
    ]);
    // 同一 batch 内同一 thread 只排一次落盘。
    expect(h.schedulePersist).toHaveBeenCalledTimes(1);
    expect(h.schedulePersist).toHaveBeenCalledWith("t1");
    expect(manual.pending).toHaveLength(0);
  });

  it("flushes queued deltas synchronously before turn/completed", () => {
    const manual = manualScheduler();
    const h = coalesceHarness({ scheduler: manual.scheduler });
    const order = recordApplyOrder(h.store);

    for (let i = 0; i < 5; i += 1) {
      h.handlers.notification!(delta("a1", String(i)));
    }
    expect(manual.pending).toHaveLength(1);
    expect(order).toEqual([]);

    h.handlers.notification!({
      method: "turn/completed",
      params: { thread_id: "t1", turn_id: "turn-1", status: "completed" },
    });

    // 5 条 delta 先按到达顺序应用，然后才是 turn/completed：零乱序。
    expect(order).toEqual([
      "item/delta",
      "item/delta",
      "item/delta",
      "item/delta",
      "item/delta",
      "turn/completed",
    ]);
    // 队列已同步排空，挂起的帧被作废。
    expect(manual.pending).toHaveLength(0);
    expect(h.batch).toHaveBeenCalledTimes(1);

    const view = h.store.peek("t1")!;
    expect(view.session.items).toEqual([
      { type: "agentMessage", id: "a1", text: "01234" },
    ]);
    expect(view.status).toBe("idle");
    expect(h.markThreadRead).toHaveBeenCalledWith("t1");
    expect(h.refreshThreads).toHaveBeenCalledTimes(1);
    // 批内 5 条合并 1 次 + turn/completed 自身直通路径 1 次（分别属于两个应用单元）。
    expect(h.schedulePersist.mock.calls.map((c) => c[0])).toEqual(["t1", "t1"]);
  });

  it("flushes queued deltas synchronously before an approval request", () => {
    const manual = manualScheduler();
    const h = coalesceHarness({ scheduler: manual.scheduler });
    const order = recordApplyOrder(h.store, "apply:");
    const realSetApproval = h.store.setApproval.bind(h.store);
    vi.spyOn(h.store, "setApproval").mockImplementation((r) => {
      order.push("approval");
      realSetApproval(r);
    });

    for (let i = 0; i < 3; i += 1) {
      h.handlers.notification!(delta("a1", `x${i}`));
    }
    expect(order).toEqual([]);
    expect(manual.pending).toHaveLength(1);

    h.handlers.approval!({
      id: "req-1",
      params: {
        thread_id: "t1",
        turn_id: "turn-1",
        request_id: 1,
        tool_name: "bash",
        tool_input: {},
        prefix_suggestion: null,
        kind: "Normal",
      },
    });

    expect(order).toEqual([
      "apply:item/delta",
      "apply:item/delta",
      "apply:item/delta",
      "approval",
    ]);
    expect(manual.pending).toHaveLength(0);
    expect(h.store.peek("t1")!.approval?.id).toBe("req-1");
    expect(h.store.peek("t1")!.session.items).toEqual([
      { type: "agentMessage", id: "a1", text: "x0x1x2" },
    ]);
  });

  it("drops queued deltas and cancels the pending frame when the connection exits", () => {
    const manual = manualScheduler();
    // 留住原始回调引用，模拟「已取消但迟到」的帧回调仍被调用：必须被 token 守卫丢弃。
    const lateCallbacks: Array<() => void> = [];
    const scheduler: FlushScheduler = (flush) => {
      lateCallbacks.push(flush);
      return manual.scheduler(flush);
    };
    const h = coalesceHarness({ scheduler });

    h.handlers.notification!(delta("a1", "stale"));
    expect(manual.pending).toHaveLength(1);

    h.handlers.status!({ state: "exited" });

    expect(manual.pending).toHaveLength(0);
    expect(h.clientDispose).toHaveBeenCalledTimes(1);
    for (const cb of lateCallbacks) cb();
    expect(h.store.peek("t1")).toBeUndefined();
    expect(h.batch).not.toHaveBeenCalled();
  });

  it("schedules persistence once per distinct thread in a batch", () => {
    const manual = manualScheduler();
    const h = coalesceHarness({ scheduler: manual.scheduler });

    h.handlers.notification!(delta("a1", "x", "t1"));
    h.handlers.notification!(delta("b1", "y", "t2"));
    h.handlers.notification!(delta("a1", "z", "t1"));
    h.handlers.notification!(delta("b1", "w", "t2"));
    h.handlers.notification!(delta("a1", "!", "t1"));
    expect(h.schedulePersist).not.toHaveBeenCalled();

    manual.runPending();

    expect(h.batch).toHaveBeenCalledTimes(1);
    // 按首次出现顺序去重：t1 先于 t2。
    expect(h.schedulePersist.mock.calls.map((c) => c[0])).toEqual(["t1", "t2"]);
    expect(h.store.peek("t1")!.session.items).toEqual([
      { type: "agentMessage", id: "a1", text: "xz!" },
    ]);
    expect(h.store.peek("t2")!.session.items).toEqual([
      { type: "agentMessage", id: "b1", text: "yw" },
    ]);
  });

  it("flushes once when a non-coalescible notification arrives", () => {
    const manual = manualScheduler();
    const h = coalesceHarness({ scheduler: manual.scheduler });
    const order = recordApplyOrder(h.store);

    h.handlers.notification!(delta("a1", "a"));
    h.handlers.notification!(delta("a1", "b"));
    h.handlers.notification!(delta("a1", "c"));
    expect(manual.pending).toHaveLength(1);

    h.handlers.notification!({
      method: "thread/notice",
      params: { thread_id: "t1", level: "Info", text: "提示" },
    });

    expect(h.batch).toHaveBeenCalledTimes(1);
    expect(manual.pending).toHaveLength(0);
    expect(order).toEqual([
      "item/delta",
      "item/delta",
      "item/delta",
      "thread/notice",
    ]);

    // 队列已空：再来一条非合批通知不会多开一次 batch。
    h.handlers.notification!({
      method: "thread/notice",
      params: { thread_id: "t1", level: "Info", text: "第二条" },
    });
    expect(h.batch).toHaveBeenCalledTimes(1);
    expect(order).toHaveLength(5);
  });

  it("applies coalescible notifications synchronously under the default vitest scheduler", () => {
    // App.test.tsx 有大量「派发 delta 后立刻断言 DOM」的同步契约（spec §3.3）。
    const flushed = vi.fn();
    const cancel = defaultFlushScheduler()(flushed);
    expect(flushed).toHaveBeenCalledTimes(1);
    cancel();

    const h = coalesceHarness();
    h.handlers.notification!(delta("a1", "he"));
    h.handlers.notification!(delta("a1", "llo"));
    expect(h.store.peek("t1")!.session.items).toEqual([
      { type: "agentMessage", id: "a1", text: "hello" },
    ]);
  });
});

describe("NotificationCoalescer", () => {
  it("flushes in arrival order and ignores cancelled callbacks", () => {
    const manual = manualScheduler();
    const batches: Notification[][] = [];
    const coalescer = new NotificationCoalescer(
      (batch) => batches.push([...batch]),
      manual.scheduler,
    );
    const n1 = delta("a1", "1");
    const n2 = delta("a1", "2");

    coalescer.push(n1);
    coalescer.push(n2);
    expect(coalescer.hasPending).toBe(true);
    expect(batches).toEqual([]);

    coalescer.flush();
    expect(batches).toEqual([[n1, n2]]);
    expect(coalescer.hasPending).toBe(false);

    // 帧已手动排空后，之前挂起的回调再被触发不得重复应用。
    manual.runPending();
    expect(batches).toHaveLength(1);
  });

  it("dispose drops the queue and ignores a late frame callback", () => {
    const late: Array<() => void> = [];
    const scheduler: FlushScheduler = (flush) => {
      late.push(flush);
      return () => {};
    };
    const batches: Notification[][] = [];
    const coalescer = new NotificationCoalescer(
      (batch) => batches.push([...batch]),
      scheduler,
    );

    coalescer.push(delta("a1", "1"));
    coalescer.dispose();
    expect(coalescer.hasPending).toBe(false);
    // dispose 之后迟到的 push 也不得重新入队。
    coalescer.push(delta("a1", "2"));
    expect(coalescer.hasPending).toBe(false);
    for (const cb of late) cb();
    expect(batches).toEqual([]);
  });

  it("drops the previous connection's pending frame when the same slot is rewired", () => {
    const manual = manualScheduler();
    const h = coalesceHarness({ scheduler: manual.scheduler });

    h.handlers.notification!(delta("a1", "stale"));
    expect(manual.pending).toHaveLength(1);

    // 同槽位换一条新连接（重连）：上一条连接的队列必须作废。
    const replacement = {
      request: vi.fn().mockResolvedValue({}),
      onNotification: () => () => {},
      onApproval: () => () => {},
      onStatus: () => () => {},
    };
    h.router(replacement as unknown as RpcClient, LOCAL_SLOT);

    expect(manual.pending).toHaveLength(0);
    expect(h.store.peek("t1")).toBeUndefined();
    expect(h.batch).not.toHaveBeenCalled();
  });

  it("exposes exactly the streaming incremental methods as coalescible", () => {
    expect([...COALESCIBLE_METHODS].sort()).toEqual([
      "item/delta",
      "item/updated",
      "thread/reasoningDelta",
    ]);
  });
});
