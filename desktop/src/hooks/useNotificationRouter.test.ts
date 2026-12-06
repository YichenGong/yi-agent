/** @vitest-environment jsdom */
import { describe, expect, it, vi } from "vitest";

import { createNotificationRouter } from "./useNotificationRouter";
import { createSubagentTraceController } from "./useSubagentTrace";
import { SubagentRailStore } from "../lib/subagents";
import { LOCAL_SLOT } from "../lib/slots";
import type { RpcClient } from "../lib/rpc";
import type { ThreadSummary, WorkspaceGroup } from "../lib/protocol";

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

function harness() {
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
    slot: LOCAL_SLOT,
    serverBindingGeneration: 0,
    connectionGeneration: 1,
    client: client as never,
  };
  trace.setConnection(connection);
  trace.setConnectionReady(connection, true);
  const sess = {
    groupsRef: { current: [] as WorkspaceGroup[] },
    pinnedRef: { current: [] as ThreadSummary[] },
    currentIdRef: { current: "t1" },
    refreshThreads,
    setRunningSubagents: vi.fn(),
  };
  const router = createNotificationRouter({
    activeSlotRef: { current: LOCAL_SLOT },
    sess: sess as never,
    prefs: { repairingRef: { current: false }, repairDismissedRef: { current: false } } as never,
    diff: {} as never,
    proc: {} as never,
    railStore,
    // 假 store 也要有 applyNotification：`thread/started`、`thread/status/updated`
    // 这类帧在刷新列表之后会继续交给它落笔（不提前 return），缺这个方法会直接 TypeError。
    store: { applyNotification: () => false } as never,
    subWindow: { current: {} } as never,
    toppedUp: { current: new Set<string>() },
    warm: { current: new Set<string>() },
    setStatus: () => {},
    setTagOverrides: () => {},
    force: () => {},
    markThreadRead: () => {},
    schedulePersist: () => {},
    selectThread: async () => "unknown" as const,
    notifySyncActivity: () => {},
    disposed: false,
    scheduleReconnect: () => {},
    acceptSideNotification: () => {},
    trace,
    changeDetailTab: () => {},
    setListSynced: () => {},
  });

  // 把 router 挂到那条客户端上，并取出它注册的回调。
  router(client as unknown as RpcClient, LOCAL_SLOT);

  return { trace, railStore, handlers, connection, client, router, refreshThreads, sess };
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
      diff: {} as never,
      proc: {} as never,
      railStore: new SubagentRailStore(),
      store: {
        applyNotification: () => false,
        forgetPushStatuses,
      } as never,
      subWindow: { current: {} } as never,
      toppedUp,
      warm,
      setStatus,
      setTagOverrides: () => {},
      force: () => {},
      markThreadRead: () => {},
      schedulePersist: () => {},
      setListSynced,
      selectThread: async () => "unknown" as const,
      notifySyncActivity: () => {},
      disposed: false,
      scheduleReconnect,
      acceptSideNotification: () => {},
      trace,
      changeDetailTab: () => {},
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
      diff: {} as never,
      proc: {} as never,
      railStore: new SubagentRailStore(),
      store: { applyNotification: () => false } as never,
      subWindow: { current: {} } as never,
      toppedUp: { current: new Set<string>() },
      warm: { current: new Set<string>() },
      setStatus: () => {},
      setTagOverrides: () => {},
      force: () => {},
      markThreadRead: () => {},
      schedulePersist: () => {},
      selectThread: async () => "unknown" as const,
      notifySyncActivity: () => {},
      disposed: false,
      scheduleReconnect: () => {},
      acceptSideNotification: () => {},
      trace: createSubagentTraceController(),
      changeDetailTab: () => {},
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
