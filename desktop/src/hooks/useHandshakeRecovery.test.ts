/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { createHandshakeRecovery, planTailPrefetch } from "./useHandshakeRecovery";
import type { PrefetchedTail } from "./useHandshakeRecovery";
import { REMOTE_STORAGE_KEY } from "../lib/remoteConfig";
import { SELECTED_THREAD_KEY } from "../lib/selectedThread";
import { THREAD_LIST_CACHE_KEY } from "../lib/sessionCache";
import { ClientRegistry } from "../lib/clientRegistry";
import { LOCAL_SLOT } from "../lib/slots";
import type { RpcClient } from "../lib/rpc";
import type { HandshakePerfSummary, SelectPath } from "../lib/handshakePerf";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";

/**
 * 握手与轨迹就绪的**顺序**契约。
 *
 * 真实故障是「快速重连时前一轮 initialize 的回包晚到」：它会把一条刚开始
 * 初始化的连接标成就绪，此后每个 watch 都撞 `-32010`，界面却已经放行动作按钮。
 * 判据只有两条，都在这里钉住：
 *
 * 1. `onTraceHandshakeStart` 在**第一个 await 之前**被调用（否则「开始」本身
 *    就落在了别人的 epoch 里）；
 * 2. `onTraceHandshakeReady` 在 `initialize` 成功之后、`setStatus("connected")`
 *    之前被调用，且失败路径一次也不调。
 *
 * 这里不建真实 transport：夹具只回答握手真正读到的几个方法，其余一律拒绝，
 * 这样「握手多读了一个方法」会以失败的断言暴露，而不是静默通过。
 */

/** 一个可手动结算的 Promise：并发类断言要先把回包扣住。 */
function deferred<T = unknown>() {
  let resolve!: (value: T) => void;
  let reject!: (error: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

/** 让所有已排队的微任务跑完（含握手内部的 await 链）。 */
const flush = () => new Promise<void>((resolve) => setTimeout(resolve, 0));

function harness(
  options: {
    failInitialize?: boolean;
    initializeDeferred?: boolean;
    flags?: Array<{ name: string; enabled: unknown }>;
    /** `ui/settings/read` 的额外字段（如 `dynamic_island_enabled`）。 */
    settings?: Record<string, unknown>;
    /** 模拟「用户已经拨过灵动岛开关」，此时握手不该覆盖它。 */
    islandTouched?: boolean;
    /** 模拟「用户已经拨过推理速度可视化开关」，此时握手不该覆盖它。 */
    inferenceTelemetryTouched?: boolean;
    /** 模拟「用户已经拨过实时演播台开关」，此时握手不该覆盖它。 */
    liveStageTouched?: boolean;
    /** 模拟「用户已经拨过 CES Demo 模式开关」，此时握手不该覆盖它。 */
    cesDemoTouched?: boolean;
    /** 模拟「用户已经拨过可折叠执行过程开关」，此时握手不该覆盖它。 */
    collapsibleTurnProcessTouched?: boolean;
    /** 模拟「用户已经改过界面语言」，此时握手不该覆盖它。 */
    languageTouched?: boolean;
    /**
     * 逐方法的替身，优先于下面的默认表。用来扣住某些回包（并发断言）
     * 或让它们失败（降级断言）。
     */
    methods?: Record<string, (params: unknown) => Promise<unknown>>;
    /** `workspace/list` 的替身；记录仍由夹具统一做。 */
    refreshWorkspaces?: () => Promise<void>;
    selectThread?: (
      id: string,
      opts?: { forceResume?: boolean; prefetched?: PrefetchedTail },
    ) => Promise<SelectPath | void>;
    /** 模拟手机端（持久化了远端配对）。默认桌面。 */
    remote?: boolean;
    /** 逐线程的预取裁决输入；返回 `null` = 这条不预取。 */
    prefetchInputs?: (threadId: string) => {
      syncAction: "full" | "none" | "drop" | undefined;
      hasCachedItems: boolean;
      lastServerItemId: string | null;
    } | null;
    /** `applyPrefetchedTail` 的替身；默认记一条事件。 */
    applyPrefetchedTail?: (
      threadId: string,
      mode: "tail" | "after",
      res: unknown,
    ) => void;
    /** `thread/readItems` 的替身。 */
    readItems?: (params: unknown) => Promise<unknown>;
    /** 握手开始时内存里的分组列表（ETag 命中 304 时这就是最终列表）。 */
    initialGroups?: unknown[];
    /** 握手开始时内存里的置顶列表。 */
    initialPinned?: unknown[];
    /** 握手开始时内存里持有的列表 ETag。 */
    initialEtag?: string | null;
    /**
     * 已登记的连接表。缺省为空表（此时 `forGlobalReads()` 回落成活动 client）。
     * 远端槽位用例用它放一个**本地** client，验证 `flags/list` 问的是槽位而不是
     * 「当前活动连接」——远端在跑自己的二进制，它的 flag 值描述的是那台机器。
     */
    registry?: ClientRegistry<RpcClient>;
    /** `build/info` 报上来的服务端版本（缺省不记录）。 */
    setServerVersion?: (v: string | null) => void;
  } = {},
) {
  const events: string[] = [];
  const requests: string[] = [];
  const perfSummaries: HandshakePerfSummary[] = [];
  const groupSets: unknown[] = [];
  const pinnedSets: unknown[] = [];
  const runningSubagentSets: number[] = [];
  /** 握手期间的 `store.seed` 次数（304 路径仍必须 seed 一次）。 */
  let seedCalls = 0;
  const listEtagRef: { current: string | null } = {
    current: options.initialEtag ?? null,
  };
  let finishInitialize: (() => void) | null = null;
  /** 可被用例改写的「当前客户端」：过期回包守卫靠它判定。 */
  const clientRef: { current: RpcClient | null } = { current: null };

  const client = {
    request: (method: string, params: unknown) => {
      requests.push(method);
      if (method === "initialize") events.push("initialize");
      const override = options.methods?.[method];
      if (override !== undefined) return override(params);
      if (method === "initialize") {
        if (options.failInitialize) return Promise.reject(new Error("nope"));
        if (options.initializeDeferred) {
          return new Promise((resolve) => {
            finishInitialize = () => resolve({});
          });
        }
        return Promise.resolve({});
      }
      if (method === "build/info") return Promise.resolve({ build_kind: "release" });
      if (method === "ui/settings/read")
        return Promise.resolve({ theme: "dark", ...(options.settings ?? {}) });
      if (method === "flags/list") {
        if (!options.flags) return Promise.reject(new Error("no flags fixture"));
        return Promise.resolve({ flags: options.flags });
      }
      if (method === "thread/listAll") return Promise.resolve({ groups: [] });
      if (method === "thread/readItems") {
        return options.readItems
          ? options.readItems(params)
          : Promise.resolve({ items: [] });
      }
      if (method === "thread/subscribe") return Promise.resolve({});
      return Promise.reject(new Error("unexpected RPC: " + method));
    },
  } as unknown as RpcClient;
  clientRef.current = client;

  const handshake = createHandshakeRecovery({
    clientRef,
    registryRef: { current: options.registry ?? new ClientRegistry<RpcClient>() },
    syncPlanRef: { current: null },
    sess: {
      refreshWorkspaces: async () => {
        requests.push("workspace/list");
        if (options.refreshWorkspaces) await options.refreshWorkspaces();
      },
      setGroups: (groups: unknown) => void groupSets.push(groups),
      setPinned: (pinned: unknown) => void pinnedSets.push(pinned),
      setRunningSubagents: (n: number) => void runningSubagentSets.push(n),
      currentIdRef: { current: null },
      groupsRef: { current: options.initialGroups ?? [] },
      pinnedRef: { current: options.initialPinned ?? [] },
      listEtagRef,
    } as never,
    prefs: {
      setRelayUrl: () => {},
      themeTouchedRef: { current: true },
      confirmedThemeRef: { current: "dark" },
      setTheme: () => {},
      languageTouchedRef: { current: options.languageTouched ?? false },
      confirmedLanguageRef: { current: "auto" },
      setLanguage: (v: string) => events.push(`lang:${v}`),
      setFontScaleFromServer: () => {},
      setOnboarding: () => {},
      repairDismissedRef: { current: true },
    } as never,
    store: {
      seed: () => {
        seedCalls += 1;
      },
      ids: () => [],
      view: () => ({ session: {} }),
      // 真实 store 的 `clearConnectionErrors` 会遍历并在真有清理时通知一次；
      // 此处的替身只要求「可调用且返回 boolean」，清理本身由 store 单测覆盖。
      clearConnectionErrors: (clearFn: (session: unknown) => boolean) => {
        let cleared = false;
        if (clearFn({})) cleared = true;
        return cleared;
      },
    } as never,
    isMobile: false,
    setStatus: (status: string) => events.push(`status:${status}`),
    setTagOverrides: () => {},
    setCurrentError: (msg: string) => events.push(`currentError:${msg}`),
    setBuildKind: () => {},
    setServerVersion: options.setServerVersion,
    setLeadAgentEnabled: (v: boolean) => events.push(`lead:${v}`),
    setPersistentModeFlagEnabled: (v: boolean) =>
      events.push(`persistentFlag:${v}`),
    setInferenceTelemetryEnabled: (v: boolean) => events.push(`inference:${v}`),
    setLivePreviewEnabled: (v: boolean) => events.push(`livePreview:${v}`),
    setCesDemoEnabled: (v: boolean) => events.push(`cesDemo:${v}`),
    setCollapsibleTurnProcessEnabled: (v: boolean) =>
      events.push(`collapsibleTurnProcess:${v}`),
    setIslandEnabled: (v: boolean) => events.push(`island:${v}`),
    islandTouchedRef: { current: options.islandTouched ?? false },
    inferenceTelemetryTouchedRef: {
      current: options.inferenceTelemetryTouched ?? false,
    },
    liveStageTouchedRef: {
      current: options.liveStageTouched ?? false,
    },
    cesDemoTouchedRef: {
      current: options.cesDemoTouched ?? false,
    },
    collapsibleTurnProcessTouchedRef: {
      current: options.collapsibleTurnProcessTouched ?? false,
    },
    selectThread:
      options.selectThread ??
      (async () => {
        events.push("selectThread");
        return "cache_none" as const;
      }),
    ...(options.prefetchInputs
      ? {
          prefetchInputs: (threadId: string) => {
            const answer = options.prefetchInputs!(threadId);
            if (answer === null) return { syncAction: undefined, hasCachedItems: false, lastServerItemId: null };
            return answer;
          },
          applyPrefetchedTail: (
            threadId: string,
            mode: "tail" | "after",
            res: unknown,
          ) => {
            if (options.applyPrefetchedTail) {
              options.applyPrefetchedTail(threadId, mode, res);
              return;
            }
            events.push(`prefetchApplied:${threadId}:${mode}`);
          },
        }
      : {}),
    scheduleReconnect: () => events.push("reconnect"),
    resetAttempt: () => events.push("resetAttempt"),
    buildResumeHints: () => ({}),
    sideCapability: { set: () => {}, get: () => undefined } as never,
    onTraceHandshakeStart: () => {
      events.push("traceStart");
      return 1;
    },
    onTraceHandshakeReady: () => {
      events.push("traceReady");
    },
    setListSynced: (v: boolean) => events.push(`listSynced:${v}`),
    onPerfSummary: (summary: HandshakePerfSummary) => void perfSummaries.push(summary),
  });

  return {
    handshake: () => handshake(client),
    events,
    requests,
    perfSummaries,
    groupSets,
    pinnedSets,
    runningSubagentSets,
    listEtagRef,
    get seedCalls() {
      return seedCalls;
    },
    clientRef,
    finish: () => finishInitialize?.(),
  };
}

beforeEach(() => {
  // 夹具默认模拟 Tauri 桌面壳；手机端用例再持久化配对绑定。
  stubTauriHost();
});

afterEach(() => {
  restoreTauriHost();
  vi.restoreAllMocks();
});

describe("握手与轨迹就绪的顺序", () => {
  it("看板已转正：握手照常读 flags/list，但不再消费 superpowers_kanban", async () => {
    // 看板已毕业成默认功能：`flags/list` 仍为组长开关读一次（这条不能丢），
    // 但其中残留的 `superpowers_kanban` 一律不看——夹具只回答握手真正读到的
    // 数据，因此「多读一次看板状态」会以多余事件暴露，而不是静默通过。
    const { handshake, events, requests } = harness({
      flags: [
        { name: "lead_agent", enabled: true },
        { name: "superpowers_kanban", enabled: true },
      ],
    });
    await handshake();
    // 组长那条读取路径必须还在。
    expect(requests.filter((m) => m === "flags/list")).toHaveLength(1);
    // 看板派发已整条移除：即便 flags 里带着旧键，也一条看板事件都不该出现。
    expect(events.filter((e) => e.startsWith("kanban:"))).toEqual([]);
  });

  it("flags/list 问当前槽位而不是本地全局读取器（collapsible_turn_process 只认本机槽位），且不再补建组长", async () => {
    // 本地槽位与活动槽位是两个不同的 client：组长开关（`lead_agent`）只有
    // 「活动槽位」那个才反映用户眼下所在项目的宿主。旧实现用 `forGlobalReads()`
    // （恒本地）读组长开关，于是连远端项目时侧栏会按本机的开关值渲染组长样式。
    // 可折叠执行过程（`collapsible_turn_process`）是 UI 实验开关，反过来只认
    // 本机槽位：所以本地槽位也会被 `flags/list` 问一次（且只问一次）。
    const seen = { local: 0, active: 0 };
    const local = {
      request: (method: string) => {
        if (method === "flags/list") {
          seen.local += 1;
          return Promise.resolve({
            flags: [
              { name: "lead_agent", enabled: false },
              { name: "collapsible_turn_process", enabled: false },
            ],
          });
        }
        return Promise.reject(new Error("local must only serve flags/list here"));
      },
    } as unknown as RpcClient;
    const registry = new ClientRegistry<RpcClient>();
    registry.put(LOCAL_SLOT, local);

    const { handshake, events, requests } = harness({
      registry,
      flags: [{ name: "lead_agent", enabled: true }],
      methods: {
        "flags/list": () => {
          seen.active += 1;
          return Promise.resolve({ flags: [{ name: "lead_agent", enabled: true }] });
        },
      },
    });
    await handshake();

    // 活动槽位的答案胜出（true），本地那份不被采用。
    expect(seen.active).toBe(1);
    expect(seen.local).toBe(1);
    expect(events).toContain("lead:true");
    // 可折叠执行过程开关只认本机槽位的答案（false），活动槽位（远端）那份不参与。
    expect(events).toContain("collapsibleTurnProcess:false");
    expect(events).not.toContain("collapsibleTurnProcess:true");
    // 组长由服务端 listAll 懒建，客户端不再补建：一个 thread/lead 都不该发出。
    expect(requests.filter((m) => m === "thread/lead")).toHaveLength(0);
  });

  /**
   * 长跑持久模式实验开关：与组长开关同一时机（`flags/list`）、同一 fail-closed
   * 口径。读不到 / 行缺席 / 非布尔一律按关，因为关着时前端才不把 `/persistent`
   * 摆进补全与帮助目录。
   */
  it("从 flags/list 采纳 persistent_mode 开关", async () => {
    const on = harness({ flags: [{ name: "persistent_mode", enabled: true }] });
    await on.handshake();
    expect(on.events).toContain("persistentFlag:true");

    const off = harness({ flags: [{ name: "persistent_mode", enabled: false }] });
    await off.handshake();
    expect(off.events).toContain("persistentFlag:false");
  });

  it("persistent_mode 行缺席或读失败时按关闭处理（fail-closed）", async () => {
    const missing = harness({ flags: [{ name: "lead_agent", enabled: true }] });
    await missing.handshake();
    expect(missing.events).toContain("persistentFlag:false");

    // 非布尔值（例如字符串 "true"）同样不算开启：`enabled === true` 才认。
    const bogus = harness({
      flags: [{ name: "persistent_mode", enabled: "true" }] as unknown as Array<{
        name: string;
        enabled: boolean;
      }>,
    });
    await bogus.handshake();
    expect(bogus.events).toContain("persistentFlag:false");

    // 整个 flags/list 失败（老宿主没有这个方法）：落到 catch 分支的 false。
    // 夹具在没给 `flags` 时以 reject 模拟 -32601。
    const failed = harness({});
    await failed.handshake();
    expect(failed.events).toContain("persistentFlag:false");
  });

  it("本机槽位 flags/list 返回 collapsible_turn_process=true 时回调 setCollapsibleTurnProcessEnabled(true)，且复用同一次 flags/list", async () => {
    // 只有本机槽位是活动槽位（空 registry → globalReader 回落成活动 client）：
    // 握手那条 `flags/list` 已经带回了这个 UI 实验开关，不能再多发一次 RPC。
    const { handshake, events, requests } = harness({
      flags: [
        { name: "lead_agent", enabled: true },
        { name: "collapsible_turn_process", enabled: true },
      ],
    });
    await handshake();

    expect(requests.filter((m) => m === "flags/list")).toHaveLength(1);
    expect(events).toContain("collapsibleTurnProcess:true");
    expect(events).toContain("lead:true");
  });

  it("collapsible_turn_process 缺省或不流行时回调 false（fail-closed）", async () => {
    const missing = harness({ flags: [{ name: "lead_agent", enabled: true }] });
    await missing.handshake();
    expect(missing.events).toContain("collapsibleTurnProcess:false");

    // 只认布尔 true：字符串 / 数字一律按关。
    const stringly = harness({
      flags: [{ name: "collapsible_turn_process", enabled: "true" }],
    });
    await stringly.handshake();
    expect(stringly.events).toContain("collapsibleTurnProcess:false");
  });

  it("活动槽位为远端时 collapsible_turn_process 仍从本机槽位（globalReader）读", async () => {
    const seen = { local: 0, active: 0 };
    const local = {
      request: (method: string) => {
        if (method === "flags/list") {
          seen.local += 1;
          return Promise.resolve({
            flags: [{ name: "collapsible_turn_process", enabled: true }],
          });
        }
        return Promise.reject(new Error("local must only serve flags/list here"));
      },
    } as unknown as RpcClient;
    const registry = new ClientRegistry<RpcClient>();
    registry.put(LOCAL_SLOT, local);

    const { handshake, events } = harness({
      registry,
      methods: {
        "flags/list": () => {
          seen.active += 1;
          // 远端活动槽位的答案：不含 collapsible 行（它描述的是那台机器）。
          return Promise.resolve({ flags: [{ name: "lead_agent", enabled: true }] });
        },
      },
    });
    await handshake();

    expect(seen.active).toBe(1);
    expect(seen.local).toBe(1);
    // 组长取活动槽位；可折叠执行过程取本机槽位（true）。
    expect(events).toContain("lead:true");
    expect(events).toContain("collapsibleTurnProcess:true");
  });

  it("flags/list 返回 -32601（release 构建）或失败时 collapsible_turn_process 一律 fail-closed 为 false", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    // 老宿主 / release 构建没有 flags/list：-32601，本机槽位即活动槽位。
    const notFound = harness({
      methods: {
        "flags/list": () =>
          Promise.reject(Object.assign(new Error("method not found"), { code: -32601 })),
      },
    });
    await notFound.handshake();
    expect(notFound.events).toContain("collapsibleTurnProcess:false");
    expect(notFound.events).not.toContain("collapsibleTurnProcess:true");

    // 网络失败同样按关。
    const failed = harness({
      methods: { "flags/list": () => Promise.reject(new Error("flags down")) },
    });
    await failed.handshake();
    expect(failed.events).toContain("collapsibleTurnProcess:false");

    // 活动槽位是远端时，本机槽位那份 flags/list 失败（-32601）同样按关，
    // 且不影响活动槽位的组长开关。
    const local = {
      request: (method: string) => {
        if (method === "flags/list") {
          return Promise.reject(
            Object.assign(new Error("method not found"), { code: -32601 }),
          );
        }
        return Promise.reject(new Error("local must only serve flags/list here"));
      },
    } as unknown as RpcClient;
    const registry = new ClientRegistry<RpcClient>();
    registry.put(LOCAL_SLOT, local);
    const remote = harness({
      registry,
      methods: {
        "flags/list": () => Promise.resolve({ flags: [{ name: "lead_agent", enabled: true }] }),
      },
    });
    await remote.handshake();
    expect(remote.events).toContain("lead:true");
    expect(remote.events).toContain("collapsibleTurnProcess:false");
  });

  it("用户已经拨过可折叠执行过程开关时，迟到的 flags/list 不覆盖它", async () => {
    const { handshake, events } = harness({
      flags: [{ name: "collapsible_turn_process", enabled: true }],
      collapsibleTurnProcessTouched: true,
    });
    await handshake();
    // 一次都不该写：在途回包的旧值会让开关弹回去。
    expect(events.filter((e) => e.startsWith("collapsibleTurnProcess:"))).toEqual([]);
  });

  it("从 ui/settings/read 采纳推理速度可视化开关，缺省与读失败一律关（fail-closed）", async () => {
    // 已从实验开关毕业成 preferences 里的普通偏好：与灵动岛同源，只认
    // `ui/settings/read` 的 `inference_telemetry_enabled`，release 下同样可用。
    const on = harness({
      settings: { inference_telemetry_enabled: true },
    });
    await on.handshake();
    expect(on.events).toContain("inference:true");

    // 宿主没这个键（旧偏好文件）或 value 缺失：关。
    const missing = harness();
    await missing.handshake();
    expect(missing.events).toContain("inference:false");

    // 读失败：关（按关渲染），且不阻塞握手其余部分。
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const failed = harness({
      methods: {
        "ui/settings/read": () => Promise.reject(new Error("settings down")),
      },
    });
    await failed.handshake();
    expect(failed.events).not.toContain("inference:true");
    expect(failed.events).toContain("listSynced:true");
  });

  it("推理速度可视化开关只认 true，字符串与数字一律按关", async () => {
    const stringly = harness({
      settings: { inference_telemetry_enabled: "true" },
    });
    await stringly.handshake();
    expect(stringly.events).toContain("inference:false");

    const numbery = harness({
      settings: { inference_telemetry_enabled: 1 },
    });
    await numbery.handshake();
    expect(numbery.events).toContain("inference:false");
  });

  it("flags/list 里的 inference_telemetry 行被忽略（不再从 flags 读）", async () => {
    // 旧宿主磁盘上可能还留着这个 flag 行；毕业后前端只看 ui/settings/read，
    // 残留的 flag 行不许把开关拨开。
    const { handshake, events } = harness({
      flags: [
        { name: "lead_agent", enabled: true },
        { name: "inference_telemetry", enabled: true },
      ],
    });
    await handshake();
    expect(events).toContain("inference:false");
    expect(events).not.toContain("inference:true");
  });

  it("用户已经拨过推理速度可视化开关时，迟到的 ui/settings/read 不覆盖它", async () => {
    const settings = deferred<Record<string, unknown>>();
    const h = harness({
      methods: { "ui/settings/read": () => settings.promise },
      inferenceTelemetryTouched: true,
    });
    const run = h.handshake();
    await flush();

    // 用户此刻已在设置页拨过开关：在途 read 带回的旧值必须让位。
    settings.resolve({ theme: "dark", inference_telemetry_enabled: true });
    await run;

    expect(h.events.filter((e) => e.startsWith("inference:"))).toEqual([]);
  });

  it("从 ui/settings/read 采纳实时演播台开关，缺省与读失败一律关（fail-closed）", async () => {
    // 已从实验开关毕业成 preferences 里的普通偏好：只认 `ui/settings/read`
    // 的 `live_stage_enabled`，release 构建同样可用。
    const on = harness({ settings: { live_stage_enabled: true } });
    await on.handshake();
    expect(on.events).toContain("livePreview:true");

    const missing = harness();
    await missing.handshake();
    expect(missing.events).toContain("livePreview:false");
  });

  it("实时演播台开关只认 true，字符串与数字一律按关", async () => {
    const stringly = harness({ settings: { live_stage_enabled: "true" } });
    await stringly.handshake();
    expect(stringly.events).toContain("livePreview:false");

    const numbery = harness({ settings: { live_stage_enabled: 1 } });
    await numbery.handshake();
    expect(numbery.events).toContain("livePreview:false");
  });

  it("flags/list 里的 live_preview 行被忽略（不再从 flags 读）", async () => {
    // 旧宿主磁盘上可能还留着这个 flag 行；毕业后前端只看 ui/settings/read，
    // 残留的 flag 行不许把开关拨开，flags/list 缺失也不该把它拨回去。
    const { handshake, events } = harness({
      flags: [
        { name: "lead_agent", enabled: true },
        { name: "live_preview", enabled: true },
      ],
      settings: { live_stage_enabled: false },
    });
    await handshake();
    expect(events).toContain("livePreview:false");
    expect(events).not.toContain("livePreview:true");

    // flags/list 失败（release 构建）不影响偏好采纳：读到的 true 必须保留。
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const failed = harness({
      methods: {
        "flags/list": () => Promise.reject(new Error("flags down")),
      },
      settings: { live_stage_enabled: true },
    });
    await failed.handshake();
    expect(failed.events).toContain("livePreview:true");
    expect(failed.events).not.toContain("livePreview:false");
  });

  it("用户已经拨过实时演播台开关时，迟到的 ui/settings/read 不覆盖它", async () => {
    const settings = deferred<Record<string, unknown>>();
    const h = harness({
      methods: { "ui/settings/read": () => settings.promise },
      liveStageTouched: true,
    });
    const run = h.handshake();
    await flush();

    // 用户此刻已在设置页拨过开关：在途 read 带回的旧值必须让位。
    settings.resolve({ theme: "dark", live_stage_enabled: true });
    await run;

    expect(h.events.filter((e) => e.startsWith("livePreview:"))).toEqual([]);
  });

  it("从 ui/settings/read 采纳 CES Demo 模式开关，缺省与读失败一律关（fail-closed）", async () => {
    const on = harness({ settings: { ces_demo_enabled: true } });
    await on.handshake();
    expect(on.events).toContain("cesDemo:true");

    const missing = harness();
    await missing.handshake();
    expect(missing.events).toContain("cesDemo:false");
  });

  it("CES Demo 模式开关只认 true，字符串与数字一律按关", async () => {
    const stringly = harness({ settings: { ces_demo_enabled: "true" } });
    await stringly.handshake();
    expect(stringly.events).toContain("cesDemo:false");

    const numbery = harness({ settings: { ces_demo_enabled: 1 } });
    await numbery.handshake();
    expect(numbery.events).toContain("cesDemo:false");
  });

  it("用户已经拨过 CES Demo 模式开关时，迟到的 ui/settings/read 不覆盖它", async () => {
    const settings = deferred<Record<string, unknown>>();
    const h = harness({
      methods: { "ui/settings/read": () => settings.promise },
      cesDemoTouched: true,
    });
    const run = h.handshake();
    await flush();

    settings.resolve({ theme: "dark", ces_demo_enabled: true });
    await run;

    expect(h.events.filter((e) => e.startsWith("cesDemo:"))).toEqual([]);
  });

  it("读不到 flags 时也不派发看板开关状态", async () => {
    const { handshake, events, requests } = harness();
    await handshake();
    expect(requests.filter((m) => m === "flags/list")).toHaveLength(1);
    expect(events.filter((e) => e.startsWith("kanban:"))).toEqual([]);
  });

  it("从 ui/settings/read 采纳灵动岛开关，缺省关", async () => {
    // 缺省（宿主没这个键）必须当关：旧实验开关用户升级后不该冒出浮窗。
    const off = harness();
    await off.handshake();
    expect(off.events).toContain("island:false");

    const on = harness({ settings: { dynamic_island_enabled: true } });
    await on.handshake();
    expect(on.events).toContain("island:true");
  });

  it("非布尔的灵动岛值按关处理", async () => {
    const { handshake, events } = harness({
      settings: { dynamic_island_enabled: "true" },
    });
    await handshake();
    expect(events).toContain("island:false");
  });

  it("用户已经拨过灵动岛开关时，握手不再覆盖它", async () => {
    const { handshake, events } = harness({
      settings: { dynamic_island_enabled: true },
      islandTouched: true,
    });
    await handshake();
    // 一次都不该写：在途 read 的旧值会让开关弹回去。
    expect(events.filter((e) => e.startsWith("island:"))).toEqual([]);
  });

  it("从 ui/settings/read 采纳界面语言", async () => {
    // 权威值在 preferences.json：本端首屏必须按它渲染，否则另一台设备改过
    // 语言后，这台重连会先用缓存画一帧别的语言。
    const zh = harness({ settings: { language: "zh-CN" } });
    await zh.handshake();
    expect(zh.events).toContain("lang:zh-CN");

    const en = harness({ settings: { language: "en" } });
    await en.handshake();
    expect(en.events).toContain("lang:en");
  });

  it("未设或非法的语言值回退跟随系统", async () => {
    const missing = harness();
    await missing.handshake();
    expect(missing.events).toContain("lang:auto");

    const bogus = harness({ settings: { language: "klingon" } });
    await bogus.handshake();
    expect(bogus.events).toContain("lang:auto");
  });

  it("用户已经改过语言时，握手不再覆盖它", async () => {
    const { handshake, events } = harness({
      settings: { language: "en" },
      languageTouched: true,
    });
    await handshake();
    // 在途 read 的旧值会让用户刚选的语言弹回去。
    expect(events.filter((e) => e.startsWith("lang:"))).toEqual([]);
  });

  it("不再从 flags/list 读灵动岛（它已毕业成普通偏好）", async () => {
    const { handshake, events } = harness({
      flags: [{ name: "dynamic_island", enabled: true }],
    });
    await handshake();
    // flags 里残留的旧键不许影响开关状态：只认 ui/settings/read。
    expect(events).toContain("island:false");
  });

  it("先声明开始，成功后才宣布就绪，并落在 connected 之前", async () => {
    const { handshake, events } = harness();
    await handshake();
    expect(events.indexOf("traceStart")).toBeLessThan(events.indexOf("initialize"));
    expect(events.indexOf("traceReady")).toBeGreaterThan(events.indexOf("initialize"));
    expect(events.indexOf("traceReady")).toBeLessThan(events.indexOf("status:connected"));
    // 走通的一轮握手不该排队重连：否则说明某一步把异常漏进了 catch。
    expect(events).not.toContain("reconnect");
  });

  it("initialize 失败时不宣布就绪，并且排队重试", async () => {
    const { handshake, events } = harness({ failInitialize: true });
    await handshake();
    expect(events).not.toContain("traceReady");
    expect(events).toContain("reconnect");
  });

  it("initialize 在途时还谈不上就绪", async () => {
    const { handshake, events, finish } = harness({ initializeDeferred: true });
    const run = handshake();
    await Promise.resolve();
    // 已发出 initialize，但回包未到：这一步不许有就绪。
    expect(events).toContain("initialize");
    expect(events).not.toContain("traceReady");
    finish();
    await run;
    expect(events).toContain("traceReady");
  });
});

describe("两阶段握手：连接态与内容加载解耦", () => {
  it("initialize 一回来就宣告已连接，不等列表与设置", async () => {
    const listAll = deferred();
    const settings = deferred();
    const h = harness({
      methods: {
        "thread/listAll": () => listAll.promise,
        "ui/settings/read": () => settings.promise,
      },
    });

    const run = h.handshake();
    await flush();

    // 两条关键回包都还扣着，连接态已经就绪。
    expect(h.requests).toContain("thread/listAll");
    expect(h.requests).toContain("ui/settings/read");
    expect(h.events).toContain("traceReady");
    expect(h.events).toContain("status:connected");
    expect(h.events.indexOf("traceReady")).toBeLessThan(
      h.events.indexOf("status:connected"),
    );

    listAll.resolve({ groups: [] });
    settings.resolve({ theme: "dark" });
    await run;
    // 只宣告一次：第二阶段不许再碰连接态。
    expect(h.events.filter((e) => e === "status:connected")).toHaveLength(1);
    expect(h.perfSummaries).toHaveLength(1);
  });

  it("initialize 之后六个元数据请求同一拍发出", async () => {
    // 六个回包全部扣住：串行实现会卡在第一个，根本走不到后面几个。
    const hang = (): Promise<unknown> => deferred().promise;
    const h = harness({
      methods: {
        "build/info": hang,
        "flags/list": hang,
        "ui/settings/read": hang,
        "onboarding/status": hang,
        "thread/listAll": hang,
      },
      refreshWorkspaces: async () => {
        await hang();
      },
    });

    void h.handshake();
    await flush();

    for (const method of [
      "build/info",
      "flags/list",
      "ui/settings/read",
      "onboarding/status",
      "workspace/list",
      "thread/listAll",
    ]) {
      expect(h.requests).toContain(method);
    }
  });

  it("辅助接口失败不阻断列表、listSynced 与选中", async () => {
    const warn = vi.spyOn(console, "warn").mockImplementation(() => {});
    const h = harness({
      methods: {
        "build/info": () => Promise.reject(new Error("build down")),
        "flags/list": () => Promise.reject(new Error("flags down")),
        "ui/settings/read": () => Promise.reject(new Error("settings down")),
        "thread/listAll": () =>
          Promise.resolve({
            groups: [
              { workspace: "/w", exists: true, threads: [{ thread_id: "t1" }] },
            ],
          }),
      },
    });

    await h.handshake();

    expect(h.events).toContain("listSynced:true");
    expect(h.events).toContain("selectThread");
    expect(h.events).not.toContain("reconnect");
    // 设置读失败只记日志，不改连接态、不弹错误条。
    expect(warn).toHaveBeenCalled();
    expect(h.events.some((e) => e.startsWith("currentError:"))).toBe(false);
  });

  it("thread/listAll 失败时复位 listSynced、上报并排队重连", async () => {
    const h = harness({
      methods: {
        "thread/listAll": () => Promise.reject(new Error("list down")),
      },
    });

    await h.handshake();

    expect(h.events).toContain("listSynced:false");
    expect(h.events).toContain("currentError:list down");
    expect(h.events).toContain("reconnect");
    // 失败的握手也要留下一行耗时，否则线上只看得到成功的样本。
    expect(h.perfSummaries).toHaveLength(1);
    expect(h.perfSummaries[0].ok).toBe(false);
  });

  it("旧连接的迟到回包不写入状态，也不输出耗时", async () => {
    const listAll = deferred();
    const settings = deferred();
    const h = harness({
      methods: {
        "thread/listAll": () => listAll.promise,
        "ui/settings/read": () => settings.promise,
      },
    });

    const run = h.handshake();
    await flush();
    // 新连接接管：这条 client 既不是当前客户端，也不在注册表里。
    h.clientRef.current = {
      request: () => Promise.reject(new Error("unused")),
    } as unknown as RpcClient;

    listAll.resolve({
      groups: [{ workspace: "/w", exists: true, threads: [{ thread_id: "t1" }] }],
    });
    settings.resolve({ theme: "light", dynamic_island_enabled: true });
    await run;

    // 列表、设置、选中一律不许落到新连接的状态里。
    expect(h.groupSets).toEqual([]);
    expect(h.events).not.toContain("listSynced:true");
    expect(h.events).not.toContain("selectThread");
    expect(h.events.filter((e) => e.startsWith("island:"))).toEqual([]);
    // 被取代的一轮静默丢弃：不输出耗时，避免日志混淆。
    expect(h.perfSummaries).toEqual([]);
  });
});

describe("重连退避计数在何时清零", () => {
  // 阶段 1 就清零会让「initialize 能通、thread/listAll 一直失败」的服务端
  // 半死状态下退避永远停在 500ms，变成每 500ms 一轮的疯狂重试。
  it("thread/listAll 成功后才清零退避计数", async () => {
    const h = harness();
    await h.handshake();

    expect(h.events).toContain("resetAttempt");
    // 清零必须晚于「列表已同步」：两者都在 listAll 成功之后。
    expect(h.events.indexOf("resetAttempt")).toBeGreaterThan(
      h.events.indexOf("listSynced:true"),
    );
  });

  it("thread/listAll 失败时不清零退避计数", async () => {
    const h = harness({
      methods: {
        "thread/listAll": () => Promise.reject(new Error("list down")),
      },
    });

    await h.handshake();

    expect(h.events).toContain("reconnect");
    expect(h.events).not.toContain("resetAttempt");
  });
});

describe("握手耗时埋点的准确性", () => {
  it("selectMs 在 selectThread 完成时打点，不被慢辅助元数据接口拖长", async () => {
    vi.useFakeTimers();
    try {
      const slowSettings = deferred<Record<string, unknown>>();
      const h = harness({
        methods: {
          "ui/settings/read": () => slowSettings.promise,
          "thread/listAll": () =>
            Promise.resolve({
              groups: [
                { workspace: "/w", exists: true, threads: [{ thread_id: "t1" }] },
              ],
            }),
        },
        selectThread: async () => "cache_none",
      });

      const run = h.handshake();
      // 让 initialize → thread/listAll → selectThread 全部完成，此时慢接口还没回来。
      await vi.advanceTimersByTimeAsync(20);
      // 模拟辅助接口比 selectThread 晚 2000ms 才返回。
      await vi.advanceTimersByTimeAsync(2000);
      slowSettings.resolve({ theme: "dark" });
      await run;

      expect(h.perfSummaries).toHaveLength(1);
      const summary = h.perfSummaries[0];
      expect(summary.selectPath).toBe("cache_none");
      expect(summary.selectMs).not.toBeNull();
      // selectMs 应该远小于总耗时（不能把 2000ms 的 ui/settings/read 算进来）。
      expect(summary.selectMs!).toBeLessThan(500);
      expect(summary.totalMs).toBeGreaterThanOrEqual(2000);
    } finally {
      vi.useRealTimers();
    }
  });

  it("列表为空时 selectPath 记为 empty 而不是 unknown", async () => {
    const h = harness();
    await h.handshake();
    expect(h.perfSummaries).toHaveLength(1);
    expect(h.perfSummaries[0].selectPath).toBe("empty");
  });
});

describe("首屏尾部预取", () => {
  const asRemote = () =>
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.test/ws", token: "yia_tok" }),
    );

  afterEach(() => {
    localStorage.removeItem(REMOTE_STORAGE_KEY);
    localStorage.removeItem(SELECTED_THREAD_KEY);
  });

  it("planTailPrefetch：桌面端与无目标一律不预取", () => {
    const base = {
      remote: true,
      targetId: "t1",
      syncAction: undefined,
      hasCachedItems: false,
      lastServerItemId: null,
      limit: 10,
    };
    // 桌面端：stdio 没有可省的中继 RTT，且首屏语义不同。
    expect(planTailPrefetch({ ...base, remote: false })).toBeNull();
    // 不知道读谁。
    expect(planTailPrefetch({ ...base, targetId: null })).toBeNull();
    // 服务端已判删除：读它必然是 unknown_thread，白丢一次错误。
    expect(planTailPrefetch({ ...base, syncAction: "drop" })).toBeNull();
  });

  it("planTailPrefetch：cold 读尾部，none+缓存 读差量，两者都带 compactToolCalls", () => {
    const base = {
      remote: true,
      targetId: "t1",
      hasCachedItems: false,
      lastServerItemId: null as string | null,
      limit: 10,
    };
    expect(planTailPrefetch({ ...base, syncAction: "full" })).toEqual({
      threadId: "t1",
      mode: "tail",
      params: { threadId: "t1", limit: 10, compactToolCalls: true },
    });
    // 判 none 但没有缓存内容：尾部窗口即可（没有锚点可续）。
    expect(planTailPrefetch({ ...base, syncAction: "none" })).toEqual({
      threadId: "t1",
      mode: "tail",
      params: { threadId: "t1", limit: 10, compactToolCalls: true },
    });
    expect(
      planTailPrefetch({
        ...base,
        syncAction: "none",
        hasCachedItems: true,
        lastServerItemId: "i-old",
      }),
    ).toEqual({
      threadId: "t1",
      mode: "after",
      params: {
        threadId: "t1",
        afterItemId: "i-old",
        limit: 10,
        compactToolCalls: true,
      },
    });
  });

  it("手机端 initialize 协商 gzip，桌面端不协商", async () => {
    const seen: unknown[] = [];
    const h = harness({
      remote: true,
      methods: {
        initialize: (params) => {
          seen.push(params);
          return Promise.resolve({});
        },
      },
    });
    asRemote();
    // 夹具里的 `isRemoteClient()` 读的是 localStorage；平台判定由它决定。
    await h.handshake();
    expect(seen[0]).toMatchObject({ compression: ["gzip"] });

    const desktop = harness({
      methods: {
        initialize: (params) => {
          seen.push(params);
          return Promise.resolve({});
        },
      },
    });
    localStorage.removeItem(REMOTE_STORAGE_KEY);
    await desktop.handshake();
    expect(seen[1]).not.toHaveProperty("compression");
  });

  it("listAll 还扣着时 readItems 已经并发发出，且先返回就提前落地", async () => {
    asRemote();
    const listAll = deferred();
    const reads: string[] = [];
    const h = harness({
      remote: true,
      prefetchInputs: () => ({
        syncAction: "full",
        hasCachedItems: false,
        lastServerItemId: null,
      }),
      readItems: (params) => {
        reads.push((params as { threadId: string }).threadId);
        return Promise.resolve({
          items: [{ type: "agentMessage", id: "i-1", text: "hello" }],
          hasOlder: false,
        });
      },
      methods: { "thread/listAll": () => listAll.promise },
      selectThread: async (id, opts) => {
        h_selected.push({ id, prefetched: opts?.prefetched?.threadId });
        return "readonly_tail";
      },
    });
    const h_selected: Array<{ id: string; prefetched?: string }> = [];
    localStorage.setItem(SELECTED_THREAD_KEY, "t1");

    const run = h.handshake();
    await flush();

    // 列表还没回来，读已经发出并落地——这正是省掉的那个 RTT。
    expect(reads).toEqual(["t1"]);
    expect(h.events).toContain("prefetchApplied:t1:tail");

    listAll.resolve({
      groups: [{ workspace: "/w", exists: true, threads: [{ thread_id: "t1" }] }],
    });
    await run;

    // 只会有一条读：selectThread 复用同一个在途 promise，不重发。
    expect(reads).toEqual(["t1"]);
    // 且预取确实被交接过去（同一条会话才交）。
    expect(h_selected).toEqual([{ id: "t1", prefetched: "t1" }]);
  });

  it("预取目标不在列表里时，握手不报错并回落到首条会话", async () => {
    asRemote();
    const reads: string[] = [];
    const h = harness({
      remote: true,
      prefetchInputs: () => ({
        syncAction: "full",
        hasCachedItems: false,
        lastServerItemId: null,
      }),
      readItems: (params) => {
        reads.push((params as { threadId: string }).threadId);
        // 会话已被别的端删掉：服务端回 unknown_thread。
        return Promise.reject(new Error("unknown_thread"));
      },
      methods: {
        "thread/listAll": () =>
          Promise.resolve({
            groups: [
              { workspace: "/w", exists: true, threads: [{ thread_id: "t2" }] },
            ],
          }),
      },
      selectThread: async (id, opts) => {
        selected.push({ id, prefetched: opts?.prefetched?.threadId });
        return "readonly_tail";
      },
    });
    const selected: Array<{ id: string; prefetched?: string }> = [];
    localStorage.setItem(SELECTED_THREAD_KEY, "gone");

    await h.handshake();

    // 预取的是那条已不存在的会话，随后按列表回落到 t2。
    expect(reads).toEqual(["gone"]);
    expect(selected).toEqual([{ id: "t2", prefetched: undefined }]);
    // 预取失败绝不能被当成握手失败。
    expect(h.events).not.toContain("reconnect");
    expect(h.events.some((e) => e.startsWith("currentError:"))).toBe(false);
    expect(h.perfSummaries).toHaveLength(1);
    expect(h.perfSummaries[0].ok).toBe(true);
  });

  it("判 drop 的会话不发预取读", async () => {
    asRemote();
    const reads: string[] = [];
    const h = harness({
      remote: true,
      prefetchInputs: () => ({
        syncAction: "drop",
        hasCachedItems: true,
        lastServerItemId: "i-1",
      }),
      readItems: (params) => {
        reads.push((params as { threadId: string }).threadId);
        return Promise.resolve({ items: [] });
      },
    });
    localStorage.setItem(SELECTED_THREAD_KEY, "t1");

    await h.handshake();

    expect(reads).toEqual([]);
  });

  it("桌面端不预取、也不发 thread/subscribe", async () => {
    const methods: string[] = [];
    const h = harness({
      // `remote` 缺省为假；夹具的 initialize 替身把每个方法名都记下来。
      methods: {
        "thread/subscribe": () => {
          methods.push("thread/subscribe");
          return Promise.resolve({});
        },
      },
      prefetchInputs: () => ({
        syncAction: "full",
        hasCachedItems: false,
        lastServerItemId: null,
      }),
    });
    localStorage.setItem(SELECTED_THREAD_KEY, "t1");

    await h.handshake();

    expect(methods).toEqual([]);
    expect(h.requests).not.toContain("thread/readItems");
  });
});

describe("handshake thread/listAll ETag 304", () => {
  afterEach(() => {
    vi.restoreAllMocks();
    localStorage.removeItem(REMOTE_STORAGE_KEY);
    localStorage.removeItem(SELECTED_THREAD_KEY);
    localStorage.removeItem(THREAD_LIST_CACHE_KEY);
  });

  it("sends ifNoneMatch on remote handshake and completes recovery on unchanged: true", async () => {
    // 304 路径一个字都不该落盘：把 localStorage 的写入记下来，只看列表缓存那个键。
    const setItem = vi.spyOn(Storage.prototype, "setItem");
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "tok" }),
    );
    setItem.mockClear();
    const cachedGroups = [
      {
        workspace: "/w",
        exists: true,
        threads: [
          {
            thread_id: "t1",
            cwd: "/w",
            model: "m",
            created_at: 1,
            updated_at: 1,
            title: null,
          },
        ],
      },
    ];
    let seenParams: unknown;
    const selected: string[] = [];
    const h = harness({
      remote: true,
      initialGroups: cachedGroups,
      initialPinned: [],
      initialEtag: "v1:1111222233334444",
      methods: {
        "thread/listAll": async (params) => {
          seenParams = params;
          return { unchanged: true, etag: "v1:1111222233334444" };
        },
      },
      selectThread: async (id) => {
        selected.push(id);
        return "cache_none";
      },
    });

    await h.handshake();

    expect(seenParams).toEqual({ ifNoneMatch: "v1:1111222233334444" });
    expect(h.groupSets).toEqual([]);
    // 304 之后整段跳过：内存里的列表本就是权威值，重设只会白渲染；
    // 落盘缓存同样一个字都不该写（写下去等于把 etag 再写一遍）。
    expect(h.pinnedSets).toEqual([]);
    const cacheWrites = setItem.mock.calls.filter(([k]) => k === THREAD_LIST_CACHE_KEY);
    expect(cacheWrites).toEqual([]);
    expect(h.seedCalls).toBe(1);
    expect(h.events).toContain("listSynced:true");
    expect(h.events).toContain("resetAttempt");
    expect(selected).toEqual(["t1"]);
  });

  it("clears the etag and refetches when unchanged: true lands on an emptied memory list", async () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "tok" }),
    );
    const serverGroups = [
      {
        workspace: "/w",
        exists: true,
        threads: [
          {
            thread_id: "t9",
            cwd: "/w",
            model: "m",
            created_at: 1,
            updated_at: 3,
            title: null,
          },
        ],
      },
    ];
    // 内存列表为空（组与置顶都是），但缓存里还躺着一个 etag：模拟「列表在握手
    // 期间被清空」这种状态。`buildListAllParams` 对空列表一律不带 `ifNoneMatch`，
    // 所以第一问只能是 `{}`，而真实服务端对不带 `ifNoneMatch` 的请求**永远**回
    // 全量（`apply_list_etag` 只在 ifNoneMatch 命中时才回 unchanged）——因此这是
    // 一条**纯防御性**分支：真实服务端产不出这个响应，这里只验证「万一收到
    // unchanged，必须清 etag 并再问一次全量，绝不能就地当空列表收尾」。
    const seenParams: unknown[] = [];
    let answeredUnchanged = false;
    const h = harness({
      remote: true,
      initialGroups: [],
      initialPinned: [],
      initialEtag: "v1:1111222233334444",
      methods: {
        "thread/listAll": async (params) => {
          seenParams.push(params);
          if (!answeredUnchanged) {
            answeredUnchanged = true;
            return { unchanged: true, etag: "v1:1111222233334444" };
          }
          return { groups: serverGroups, pinned: [], etag: "v1:aaaabbbbccccdddd" };
        },
      },
    });

    await h.handshake();

    // 恰好两次请求，参数分别是 `{}` 与 `{}`（空列表永远不带 ifNoneMatch；
    // 第二次是清掉 etag 后的补全量请求）。
    expect(seenParams).toEqual([{}, {}]);
    expect(h.requests.filter((m) => m === "thread/listAll")).toHaveLength(2);
    // 第二次全量被采纳：setGroups 一次、setPinned 一次、seed 一次。
    expect(h.groupSets).toEqual([serverGroups]);
    expect(h.pinnedSets).toEqual([[]]);
    expect(h.seedCalls).toBe(1);
    expect(h.events).toContain("listSynced:true");
    expect(h.listEtagRef.current).toBe("v1:aaaabbbbccccdddd");
  });

  it("falls back cleanly when an old server returns groups without etag", async () => {
    // 正向对照：全量路径**会**写列表缓存。若没有这条，上面 304 用例里
    // 「一次都没写」就可能只是探针失灵而不是真的跳过。
    const setItem = vi.spyOn(Storage.prototype, "setItem");
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "tok" }),
    );
    const serverGroups = [
      {
        workspace: "/w",
        exists: true,
        threads: [
          {
            thread_id: "t2",
            cwd: "/w",
            model: "m",
            created_at: 1,
            updated_at: 2,
            title: null,
          },
        ],
      },
    ];
    const h = harness({
      remote: true,
      initialGroups: serverGroups,
      initialPinned: [],
      initialEtag: "v1:1111222233334444",
      methods: {
        "thread/listAll": async () => ({ groups: serverGroups, pinned: [] }),
      },
    });

    await h.handshake();

    expect(h.groupSets).toHaveLength(1);
    expect(setItem.mock.calls.filter(([k]) => k === THREAD_LIST_CACHE_KEY)).toHaveLength(1);
    expect(h.listEtagRef.current).toBeNull();
    expect(h.events).toContain("listSynced:true");
  });

  it("marks listSynced false when the empty-list fallback refetch throws", async () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "tok" }),
    );
    let calls = 0;
    const h = harness({
      remote: true,
      initialGroups: [],
      initialPinned: [],
      initialEtag: "v1:1111222233334444",
      methods: {
        "thread/listAll": async () => {
          calls += 1;
          if (calls === 1) {
            return { unchanged: true, etag: "v1:1111222233334444" };
          }
          throw new Error("refetch boom");
        },
      },
    });

    await h.handshake();

    expect(calls).toBe(2);
    expect(h.listEtagRef.current).toBeNull();
    expect(h.events).toContain("listSynced:false");
    expect(h.events).not.toContain("listSynced:true");
  });

  it("initializes runningSubagents from a full thread/listAll on handshake", async () => {
    // spec §3.2：冷启动/重连的权威计数取自全量回包。广播只在数字变化时触发，
    // 若既有 subagent 稳定在跑，缺这一步就会一直显示 0。
    const serverGroups = [
      {
        workspace: "/w",
        exists: true,
        threads: [
          {
            thread_id: "t1",
            cwd: "/w",
            model: "m",
            created_at: 1,
            updated_at: 1,
            title: null,
          },
        ],
      },
    ];
    const h = harness({
      remote: true,
      initialGroups: [],
      initialPinned: [],
      methods: {
        "thread/listAll": async () => ({
          groups: serverGroups,
          pinned: [],
          running_subagents: 3,
        }),
      },
    });

    await h.handshake();

    expect(h.runningSubagentSets).toEqual([3]);
  });

  it("leaves runningSubagents at 0 when an old server omits the field", async () => {
    const h = harness({
      remote: true,
      initialGroups: [],
      initialPinned: [],
      methods: {
        "thread/listAll": async () => ({ groups: [], pinned: [] }),
      },
    });

    await h.handshake();

    expect(h.runningSubagentSets).toEqual([]);
  });
});

describe("handshake lanUrls persistence", () => {
  afterEach(() => {
    localStorage.removeItem(REMOTE_STORAGE_KEY);
    localStorage.removeItem(SELECTED_THREAD_KEY);
  });

  it("persists lanUrls returned by initialize on remote clients", async () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({ url: "wss://relay.example.com/ws", token: "yia_tok" }),
    );
    const h = harness({
      remote: true,
      methods: {
        initialize: async () => ({
          lanUrls: ["ws://192.168.1.5:19735/ws"],
        }),
      },
    });

    await h.handshake();

    const stored = JSON.parse(localStorage.getItem(REMOTE_STORAGE_KEY)!);
    expect(stored.lanUrls).toEqual(["ws://192.168.1.5:19735/ws"]);
    expect(stored.url).toBe("wss://relay.example.com/ws");
    expect(stored.token).toBe("yia_tok");
  });

  it("leaves existing config intact when an old server omits lanUrls", async () => {
    localStorage.setItem(
      REMOTE_STORAGE_KEY,
      JSON.stringify({
        url: "wss://relay.example.com/ws",
        token: "yia_tok",
        lanUrls: ["ws://192.168.1.5:19735/ws"],
      }),
    );
    const h = harness({
      remote: true,
      methods: {
        initialize: async () => ({}),
      },
    });

    await h.handshake();

    const stored = JSON.parse(localStorage.getItem(REMOTE_STORAGE_KEY)!);
    expect(stored.lanUrls).toEqual(["ws://192.168.1.5:19735/ws"]);
  });
});

describe("build/info 版本上报", () => {
  it("reports build/info version via setServerVersion", async () => {
    const setServerVersion = vi.fn();
    const h = harness({
      setServerVersion,
      methods: {
        "build/info": () =>
          Promise.resolve({ build_kind: "dev", version: "0.1.26" }),
      },
    });
    await h.handshake();
    expect(setServerVersion).toHaveBeenCalledWith("0.1.26");
  });

  it("clears the server version when build/info fails or omits version", async () => {
    vi.spyOn(console, "warn").mockImplementation(() => {});
    const failed = vi.fn();
    const failHarness = harness({
      setServerVersion: failed,
      methods: {
        "build/info": () => Promise.reject(new Error("build down")),
      },
    });
    await failHarness.handshake();
    expect(failed).toHaveBeenCalledWith(null);

    const missing = vi.fn();
    const missingHarness = harness({
      setServerVersion: missing,
      methods: {
        "build/info": () => Promise.resolve({ build_kind: "release" }),
      },
    });
    await missingHarness.handshake();
    expect(missing).toHaveBeenCalledWith(null);
  });
});
