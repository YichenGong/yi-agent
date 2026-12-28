/** @vitest-environment jsdom */
import { describe, expect, it, vi } from "vitest";

import { createNotificationRouter } from "./useNotificationRouter";
import { createSubagentTraceController } from "./useSubagentTrace";
import { InferenceTelemetryStore } from "../lib/inferenceTelemetry";
import { SubagentRailStore } from "../lib/subagents";
import { LOCAL_SLOT } from "../lib/slots";
import { ThreadStore } from "../lib/threadStore";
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

/**
 * 最小假 store：`exited` 路径除 applyNotification 外还会调
 * `ids` / `peek` / `markThreadsInterrupted` / `mutateSession` / `forgetPushStatuses`。
 * 与具体断言无关的用例用默认 no-op，不关心这些副作用。
 */
function storeStub(overrides: Record<string, unknown> = {}) {
  return {
    applyNotification: () => false,
    ids: () => [] as string[],
    peek: () => undefined,
    markThreadsInterrupted: () => {},
    mutateSession: () => {},
    forgetPushStatuses: () => {},
    ...overrides,
  };
}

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
      diff: {} as never,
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
      changeDetailTab: () => {},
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
      diff: {} as never,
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
      changeDetailTab: () => {},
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
});
