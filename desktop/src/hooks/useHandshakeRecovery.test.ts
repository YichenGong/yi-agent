/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";

import { createHandshakeRecovery } from "./useHandshakeRecovery";
import { SideExitCoordinator } from "../lib/sideExit";
import { ClientRegistry } from "../lib/clientRegistry";
import { LOCAL_SLOT } from "../lib/slots";
import type { RpcClient } from "../lib/rpc";
import type { HandshakePerfSummary, SelectPath } from "../lib/handshakePerf";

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
    flags?: Array<{ name: string; enabled: boolean }>;
    /** `ui/settings/read` 的额外字段（如 `dynamic_island_enabled`）。 */
    settings?: Record<string, unknown>;
    /** 模拟「用户已经拨过灵动岛开关」，此时握手不该覆盖它。 */
    islandTouched?: boolean;
    /**
     * 逐方法的替身，优先于下面的默认表。用来扣住某些回包（并发断言）
     * 或让它们失败（降级断言）。
     */
    methods?: Record<string, (params: unknown) => Promise<unknown>>;
    /** `workspace/list` 的替身；记录仍由夹具统一做。 */
    refreshWorkspaces?: () => Promise<void>;
    selectThread?: (
      id: string,
      opts?: { forceResume?: boolean },
    ) => Promise<SelectPath | void>;
  } = {},
) {
  const events: string[] = [];
  const requests: string[] = [];
  const perfSummaries: HandshakePerfSummary[] = [];
  const groupSets: unknown[] = [];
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
      return Promise.reject(new Error("unexpected RPC: " + method));
    },
  } as unknown as RpcClient;
  clientRef.current = client;

  const handshake = createHandshakeRecovery({
    sideExits: new SideExitCoordinator(() => {}),
    activeSlotRef: { current: LOCAL_SLOT },
    clientRef,
    registryRef: { current: new ClientRegistry<RpcClient>() },
    syncPlanRef: { current: null },
    leadEnsured: { current: false },
    sess: {
      refreshWorkspaces: async () => {
        requests.push("workspace/list");
        if (options.refreshWorkspaces) await options.refreshWorkspaces();
      },
      setGroups: (groups: unknown) => void groupSets.push(groups),
      setPinned: () => {},
      currentIdRef: { current: null },
    } as never,
    prefs: {
      setRelayUrl: () => {},
      themeTouchedRef: { current: true },
      confirmedThemeRef: { current: "dark" },
      setTheme: () => {},
      setFontScaleFromServer: () => {},
      setOnboarding: () => {},
      repairDismissedRef: { current: true },
    } as never,
    store: { seed: () => {}, ids: () => [], view: () => ({ session: {} }) } as never,
    isMobile: false,
    setStatus: (status: string) => events.push(`status:${status}`),
    setTagNames: () => {},
    setCurrentError: (msg: string) => events.push(`currentError:${msg}`),
    setBuildKind: () => {},
    setLeadAgentEnabled: () => {},
    setIslandEnabled: (v: boolean) => events.push(`island:${v}`),
    setKanbanEnabled: (v: boolean) => events.push(`kanban:${v}`),
    watchmanTouchedRef: { current: true },
    islandTouchedRef: { current: options.islandTouched ?? false },
    setWatchmanEnabled: () => {},
    force: () => {},
    selectThread:
      options.selectThread ??
      (async () => {
        events.push("selectThread");
        return "cache_none" as const;
      }),
    connectRemoteTargets: async () => {},
    scheduleReconnect: () => events.push("reconnect"),
    resetAttempt: () => events.push("resetAttempt"),
    buildResumeHints: () => ({}),
    sideStore: { bind: () => {} } as never,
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
    clientRef,
    finish: () => finishInitialize?.(),
  };
}

afterEach(() => {
  vi.restoreAllMocks();
});

describe("握手与轨迹就绪的顺序", () => {
  it("开关在握手时读一次，看板开关按 fail-closed 回灌", async () => {
    const { handshake, events } = harness({
      flags: [
        { name: "lead_agent", enabled: true },
        { name: "superpowers_kanban", enabled: true },
      ],
    });
    await handshake();
    expect(events).toContain("kanban:true");
  });

  it("读不到 flags 时看板开关按关处理", async () => {
    const { handshake, events } = harness();
    await handshake();
    expect(events).toContain("kanban:false");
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
