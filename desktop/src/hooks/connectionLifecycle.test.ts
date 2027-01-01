/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { ClientRegistry } from "../lib/clientRegistry";
import { LOCAL_SLOT, type Slot } from "../lib/slots";
import type { TraceConnection } from "../lib/subagentTraceSubscription";

/**
 * 这些用例只钉一件事：**轨迹来源的登记顺序与身份**。
 *
 * 交错顺序（登记在 `wireClient` 之前）不是风格问题：路由的回调闭包按 client
 * 反查来源，晚注册一步，握手后的第一段轨迹就会被当成未知来源丢掉。
 *
 * `RpcClient` 在这里被整体替换：真实实例要在 `-32010` 时才会调用 recovery 钩子，
 * 而那需要一整套假 transport 与错误帧。构造参数是可以直接捕获的接缝——我们要
 * 证明的正是「注入的钩子闭包里带着这条 client 与它的 slot」，用真实实例反而
 * 绕远。
 */
type CapturedRecover = ((raw: (m: string, a: unknown) => Promise<unknown>) => Promise<void>) | null;

/** 一次 `"ping"` 探活该给出什么答案。前台唤醒用例靠它分流。 */
type ProbeAnswer = "ok" | "method_not_found" | "error" | "hang";

const { constructed, probe } = vi.hoisted(() => ({
  constructed: [] as Array<{
    recover: CapturedRecover;
    disposed: boolean;
    requests: { method: string; params: unknown; via?: string }[];
  }>,
  // 默认 `hang`（不回应）：只关心轨迹登记的既有用例从不碰 `onForegroundWake`。
  probe: {
    /** 按调用顺序出队；空则用 `fallback`。 */
    queue: [] as string[],
    fallback: "hang" as string,
  },
}));

vi.mock("../lib/rpc", () => ({
  RpcClient: class {
    readonly record: {
      recover: CapturedRecover;
      disposed: boolean;
      requests: { method: string; params: unknown; via?: string }[];
    };
    constructor(
      _transport: unknown,
      recover?: (raw: (m: string, a: unknown) => Promise<unknown>) => Promise<void>,
    ) {
      this.record = { recover: recover ?? null, disposed: false, requests: [] };
      constructed.push(this.record);
    }
    async request(method: string, params: unknown) {
      this.record.requests.push({ method, params, via: "request" });
      return this.answer(method);
    }
    /** 与 `request` 同语义，但不做 `-32010` 自愈——探活要的正是这个行为。 */
    async requestRaw(method: string, params: unknown) {
      this.record.requests.push({ method, params, via: "requestRaw" });
      return this.answer(method);
    }
    private async answer(method: string) {
      if (method !== "ping") return {};
      const answer = (probe.queue.shift() ?? probe.fallback) as ProbeAnswer;
      switch (answer) {
        case "ok":
          return { ok: true };
        // 老电脑端：连接活着，只是不认识这个方法。
        case "method_not_found":
          throw { code: -32601, message: "method not found" };
        case "error":
          throw { code: -32010, message: "server not initialized" };
        case "hang":
          return new Promise(() => {});
      }
    }
    dispose() {
      this.record.disposed = true;
    }
  },
}));

const { createConnectionLifecycle } = await import("./connectionLifecycle");

function harness(overrides: { transportThrows?: boolean } = {}) {
  const order: string[] = [];
  const registered: TraceConnection[] = [];
  const wiring: { client: unknown; slot: Slot }[] = [];
  /** 跨端中继的挂载/摘除轨迹（`attach:<slot>` / `detach:<slot>`）。 */
  const peerRelay: string[] = [];
  const registryRef = { current: new ClientRegistry<{ dispose(): void }>() };
  const lifecycle = createConnectionLifecycle({
    activeSlotRef: { current: LOCAL_SLOT },
    clientRef: { current: null },
    registryRef: registryRef as never,
    restartTimer: { current: null },
    attempt: { current: 0 },
    disposed: () => false,
    toppedUp: { current: new Set<string>() },
    setStatus: () => {},
    transportFactory: () => {
      if (overrides.transportThrows) throw new Error("bad url");
      return {} as never;
    },
    recoveryRef: { current: null },
    handshake: async () => {},
    wireClient: (client, slot) => {
      order.push("wire");
      wiring.push({ client, slot });
    },
    sideCapability: { set: () => {}, get: () => undefined } as never,
    onTraceConnection: (connection) => {
      order.push("register");
      registered.push(connection);
    },
    serverBindingGeneration: () => 3,
    nextTraceConnectionGeneration: () => registered.length + 1,
    setListSynced: () => {},
    peerRelayAttach: (slot) => {
      peerRelay.push(`attach:${slot}`);
      return () => peerRelay.push(`detach:${slot}`);
    },
  });
  return { lifecycle, order, registered, wiring, peerRelay };
}

beforeEach(() => {
  constructed.length = 0;
});

describe("connectionLifecycle 的轨迹来源登记", () => {
  it("先登记来源，再挂回调", () => {
    const { lifecycle, order, registered, wiring } = harness();
    const client = lifecycle.connect();

    expect(order).toEqual(["register", "wire"]);
    expect(registered).toHaveLength(1);
    expect(registered[0]).toMatchObject({
      slot: LOCAL_SLOT,
      serverBindingGeneration: 3,
      connectionGeneration: 1,
    });
    expect(registered[0].client).toBe(client);
    expect(wiring[0]).toEqual({ client, slot: LOCAL_SLOT });
  });

  it("每个槽位建连即挂跨端中继，重连前先摘掉上一次的注册", () => {
    const { lifecycle, peerRelay } = harness();
    lifecycle.connectSlot(LOCAL_SLOT);
    expect(peerRelay).toEqual(["attach:local"]);

    // 同槽位重连：旧注册必须先摘（否则两条 client 各回一次帧）。
    lifecycle.connectSlot(LOCAL_SLOT);
    expect(peerRelay).toEqual(["attach:local", "detach:local", "attach:local"]);

    // 别的槽位互不影响：只挂不摘。
    lifecycle.connectSlot("srv-gpu");
    expect(peerRelay).toEqual([
      "attach:local",
      "detach:local",
      "attach:local",
      "attach:srv-gpu",
    ]);
  });

  it("槽位被摘掉时按槽位摘中继注册，且幂等", () => {
    const { lifecycle, peerRelay } = harness();
    lifecycle.connectSlot(LOCAL_SLOT);
    lifecycle.connectSlot("srv-gpu");
    expect(peerRelay).toEqual(["attach:local", "attach:srv-gpu"]);

    lifecycle.detachPeerRelay("srv-gpu");
    expect(peerRelay).toEqual(["attach:local", "attach:srv-gpu", "detach:srv-gpu"]);

    // 幂等：已经摘过的槽位再摘不会重复回调，本机那条也不受影响。
    lifecycle.detachPeerRelay("srv-gpu");
    lifecycle.detachPeerRelay("never-connected");
    expect(peerRelay).toEqual(["attach:local", "attach:srv-gpu", "detach:srv-gpu"]);
  });

  it("detachAllPeerRelay 摘掉所有槽位的注册，且摘过的不会再摘一次", () => {
    const { lifecycle, peerRelay } = harness();
    lifecycle.connectSlot(LOCAL_SLOT);
    lifecycle.connectSlot("srv-gpu");

    lifecycle.detachAllPeerRelay();
    expect(peerRelay).toEqual([
      "attach:local",
      "attach:srv-gpu",
      "detach:local",
      "detach:srv-gpu",
    ]);

    lifecycle.detachAllPeerRelay();
    expect(peerRelay).toHaveLength(4);
  });

  it("只对活动槽位复位列表对账状态，副项目建连不动它", () => {
    // 手机上每个远端项目各一条连接。副项目建连/重连时若把「已对账」抹掉，
    // 主项目就会永久停在「未同步」，发送被永久拦住。
    const calls: boolean[] = [];
    const registryRef = { current: new ClientRegistry<{ dispose(): void }>() };
    const lifecycle = createConnectionLifecycle({
      activeSlotRef: { current: "remote-a" },
      clientRef: { current: null },
      registryRef: registryRef as never,
      restartTimer: { current: null },
      attempt: { current: 0 },
      disposed: () => false,
      toppedUp: { current: new Set<string>() },
      setStatus: () => {},
      transportFactory: () => ({}) as never,
      recoveryRef: { current: null },
      handshake: async () => {},
      wireClient: () => {},
      sideCapability: { set: () => {}, get: () => undefined } as never,
      onTraceConnection: () => {},
      serverBindingGeneration: () => 0,
      nextTraceConnectionGeneration: () => 1,
      setListSynced: (v: boolean) => calls.push(v),
    });

    // 副项目：不该产生任何复位。
    lifecycle.reconnectSlot("remote-b");
    expect(calls).toEqual([]);
    // 活动槽位：必须复位。
    lifecycle.reconnectSlot("remote-a");
    expect(calls).toEqual([false]);
  });

  it("中继自愈钩子带上发起它的那条连接与槽位", async () => {
    const recovery = vi.fn().mockResolvedValue(undefined);
    const order: string[] = [];
    const registryRef = { current: new ClientRegistry<{ dispose(): void }>() };
    const lifecycle = createConnectionLifecycle({
      activeSlotRef: { current: "remote-a" },
      clientRef: { current: null },
      registryRef: registryRef as never,
      restartTimer: { current: null },
      attempt: { current: 0 },
      disposed: () => false,
      toppedUp: { current: new Set<string>() },
      setStatus: () => {},
      transportFactory: () => ({}) as never,
      // 钩子是 `(raw, client, slot)`：生命周期这一层要把它闭包到具体连接上。
      recoveryRef: { current: recovery as never },
      handshake: async () => {},
      wireClient: () => {},
      sideCapability: { set: () => {}, get: () => undefined } as never,
      onTraceConnection: () => {
        order.push("register");
      },
      serverBindingGeneration: () => 0,
      nextTraceConnectionGeneration: () => 1,
      setListSynced: () => {},
    });

    lifecycle.connect();
    const record = constructed[constructed.length - 1];
    const raw = vi.fn().mockResolvedValue(undefined);
    await record.recover!(raw);

    // 三个参数一个都不能少：少了 client/slot，恢复期间的「就绪」就无从归属。
    expect(recovery).toHaveBeenCalledTimes(1);
    expect(recovery.mock.calls[0][0]).toBe(raw);
    expect(recovery.mock.calls[0][2]).toBe("remote-a");
    expect(recovery.mock.calls[0][1]).toBeTruthy();
  });

  it("transport 建不起来时不登记来源", () => {
    const { lifecycle, registered } = harness({ transportThrows: true });
    expect(() => lifecycle.connect()).toThrow();
    expect(registered).toHaveLength(0);
  });
});

/**
 * 前台切回的探活与分流（stage 3 spec §3.1）。
 *
 * 旧行为是「一到前台就销毁重连」——用户切去微信几秒回来也要再等一轮建连与
 * 握手。新语义先发一次 1.5s 超时的 `"ping"`：通了就什么都不重建，只是静默
 * 刷新；超时/连接错才兜底重连。
 */
function probeHarness(opts: { aliveSlots?: Slot[]; disposed?: boolean } = {}) {
  const alive = new Set<Slot>(opts.aliveSlots ?? []);
  const handshakes: unknown[] = [];
  const slotAlive: Array<{ slot: Slot; client: unknown }> = [];
  let disposed = opts.disposed ?? false;
  const registryRef = { current: new ClientRegistry<{ dispose(): void }>() };
  const activeSlotRef = { current: LOCAL_SLOT };
  const lifecycle = createConnectionLifecycle({
    activeSlotRef,
    clientRef: { current: null },
    registryRef: registryRef as never,
    restartTimer: { current: null },
    attempt: { current: 0 },
    disposed: () => disposed,
    toppedUp: { current: new Set<string>() },
    setStatus: () => {},
    transportFactory: () => ({}) as never,
    recoveryRef: { current: null },
    handshake: async (client) => {
      handshakes.push(client);
    },
    wireClient: () => {},
    sideCapability: { set: () => {}, get: () => undefined } as never,
    onTraceConnection: () => {},
    serverBindingGeneration: () => 0,
    nextTraceConnectionGeneration: () => 1,
    setListSynced: () => {},
    onSlotAlive: (slot, client) => slotAlive.push({ slot, client }),
    // 短超时：用例推进 fake timers 到位即可，不必真的等 1.5s。
    probeTimeoutMs: 50,
  });
  // 预先按槽位建好连接，模拟「App 已连上本地 + N 个远端项目」。
  // 必须走 `connectSlot`：注册表里要放的是**真的**（被 mock 替换的）RpcClient
  // 实例，否则 `probeSlot` 拿到的对象没有 `.request`，探活会走异常分支。
  for (const slot of new Set<Slot>([LOCAL_SLOT, ...alive])) {
    lifecycle.connectSlot(slot);
  }
  const clientsBefore = constructed.length;
  const setDisposed = (v: boolean) => {
    disposed = v;
  };
  return {
    lifecycle,
    registryRef,
    handshakes,
    slotAlive,
    clientsBefore,
    setDisposed,
    // 只数既有连接上的 ping：重连后新建的客户端不算探活。
    pingRequests: () =>
      constructed
        .slice(0, clientsBefore)
        .flatMap((r) => r.requests.filter((q) => q.method === "ping")),
  };
}

const settleIo = async () => {
  // 让 `Promise.race` 的落定分支跑完（真实 rpc mock 的 request 是 async）。
  for (let i = 0; i < 4; i++) await Promise.resolve();
};

describe("connectionLifecycle 的前台探活", () => {
  beforeEach(() => {
    vi.useFakeTimers();
    probe.queue.length = 0;
    probe.fallback = "hang";
    Object.defineProperty(document, "visibilityState", {
      value: "visible",
      configurable: true,
    });
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("ping 成功即视为存活：不重建连接，只回调 onSlotAlive", async () => {
    probe.queue = ["ok"];
    const h = probeHarness();
    const existing = h.registryRef.current.get(LOCAL_SLOT);

    h.lifecycle.onForegroundWake();
    await settleIo();

    expect(h.pingRequests()).toHaveLength(1);
    // 存活 = 一个客户端都不新建、不跑握手。
    expect(constructed.length).toBe(h.clientsBefore);
    expect(h.handshakes).toHaveLength(0);
    expect(h.slotAlive).toEqual([{ slot: LOCAL_SLOT, client: existing }]);
  });

  it("老电脑端返回 -32601（method not found）同样判为存活", async () => {
    probe.queue = ["method_not_found"];
    const h = probeHarness();

    h.lifecycle.onForegroundWake();
    await settleIo();

    expect(constructed.length).toBe(h.clientsBefore);
    expect(h.slotAlive).toHaveLength(1);
    expect(h.slotAlive[0].slot).toBe(LOCAL_SLOT);
  });

  it("探活超时：兜底重建客户端并重新握手", async () => {
    // fallback = hang：这条连接半开，永不回包。
    const h = probeHarness();

    h.lifecycle.onForegroundWake();
    await vi.advanceTimersByTimeAsync(50);
    await settleIo();

    expect(constructed.length).toBe(h.clientsBefore + 1);
    expect(h.handshakes).toHaveLength(1);
    expect(h.slotAlive).toHaveLength(0);
  });

  it("探活必须走不再自愈的原始请求路径", async () => {
    // `RpcClient.request` 收到 `-32010` 会先重新握手再重发（rpc.ts 的自愈）。
    // 探活若走那条路径，服务端换个进程后手机看到的是「握手成功」而不是
    // 「这条连接已失效」：旧 socket 被悄悄复用，既不重连也不刷新，
    // 与 spec §3.1「旧 socket 收到 -32010 ⇒ 探活判失效」相反。
    probe.queue = ["ok"];
    const h = probeHarness();

    h.lifecycle.onForegroundWake();
    await settleIo();

    const client = constructed[constructed.length - 1]!;
    // 走 request 就等于把 -32010 交给自愈吞掉。
    expect(client.requests.map((r) => r.via)).not.toContain("request");
    expect(client.requests.filter((r) => r.method === "ping").every((r) => r.via === "requestRaw")).toBe(true);
  });

  it("探活返回 -32010 / 连接错误：同样兜底重连", async () => {
    probe.queue = ["error"];
    const h = probeHarness();

    h.lifecycle.onForegroundWake();
    await settleIo();

    expect(constructed.length).toBe(h.clientsBefore + 1);
    expect(h.handshakes).toHaveLength(1);
    expect(h.slotAlive).toHaveLength(0);
  });

  it("探活在途时重复触发：防重入，不并发发第二次 ping", async () => {
    probe.queue = ["ok"];
    const h = probeHarness();

    h.lifecycle.onForegroundWake();
    h.lifecycle.onForegroundWake();
    h.lifecycle.onForegroundWake();
    await settleIo();

    // 三条可见性事件只换来一次探活；否则手机快速连切前后台就是探活风暴。
    expect(h.pingRequests()).toHaveLength(1);
    expect(h.slotAlive).toHaveLength(1);
  });

  it("多槽位：存活槽位不重建，超时槽位单独重连", async () => {
    // `probe.queue` 按**探活调用顺序**出队，故本用例依赖「local 先于 remote-a」。
    // 该顺序由 `ClientRegistry` 是 `Map`、`keys()` 保持插入序保证，而
    // `probeHarness` 先建 local。此处显式断言这条前置条件：将来若 `keys()`
    // 改成别的顺序，失败信息会直接指向原因，而不是变成一条看不懂的断言。
    probe.queue = ["ok", "hang"];
    const h = probeHarness({ aliveSlots: ["remote-a"] });
    expect(h.registryRef.current.keys()).toEqual([LOCAL_SLOT, "remote-a"]);
    const local = h.registryRef.current.get(LOCAL_SLOT);

    h.lifecycle.onForegroundWake();
    // 两个槽位都发了探活。第一个（local）立刻回 ok；第二个（remote-a）挂着。
    expect(h.pingRequests()).toHaveLength(2);
    await vi.advanceTimersByTimeAsync(50);
    await settleIo();

    // 存活的本地槽位：原实例不动，回调带上它。
    expect(h.slotAlive).toEqual([{ slot: LOCAL_SLOT, client: local }]);
    // 只有超时的远端槽位被重建（一个新的客户端 + 一次握手），本地没有。
    expect(constructed.length).toBe(h.clientsBefore + 1);
    expect(h.handshakes).toHaveLength(1);
    expect(h.registryRef.current.get(LOCAL_SLOT)).toBe(local);
  });

  it("探活期间组件被卸载：存活结论也不得回调已卸载的组件", async () => {
    // spec §3.1 第 2 条的最后一个校验：结论回来时若 `disposed()` 已置位，
    // 这次探活已经过期，不能再碰已卸载的组件。
    //
    // 钉的是**存活**分支：失效分支的 `reconnectNow()` 自己有 `disposed()`
    // 早退，所以那条路径即使少了这个 guard 也看不出差别（曾实测：删掉 guard
    // 后断 TO 半开场景仍全绿，是个空洞用例）。存活分支没有任何下游兜底，
    // 少了 guard 就会对一个已卸载组件调用 `onSlotAlive`。
    const h = probeHarness();
    probe.queue = ["ok"];

    h.lifecycle.onForegroundWake();
    h.setDisposed(true);
    await settleIo();

    expect(h.slotAlive).toHaveLength(0);
    // 全程没有任何重建：存活本就不该重建，guard 也不该误触发重连。
    expect(constructed.length).toBe(h.clientsBefore);
    expect(h.handshakes).toHaveLength(0);
  });

  it("仅剩非活动槽位时探活失败：重连该非活动槽位而不是误重连活动槽位", async () => {
    probe.queue = ["hang"];
    const h = probeHarness({ aliveSlots: ["remote-a"] });
    const oldRemote = h.registryRef.current.get("remote-a");
    // 活动槽位（LOCAL_SLOT）已被摘掉，注册表里只剩副槽位 remote-a。
    h.registryRef.current.remove(LOCAL_SLOT);
    expect(h.registryRef.current.keys()).toEqual(["remote-a"]);

    h.lifecycle.onForegroundWake();
    await vi.advanceTimersByTimeAsync(50);
    await settleIo();

    expect(constructed.length).toBe(h.clientsBefore + 1);
    expect(h.registryRef.current.get("remote-a")).not.toBe(oldRemote);
    expect(h.registryRef.current.get("remote-a")).toBeDefined();
    expect(h.registryRef.current.get(LOCAL_SLOT)).toBeUndefined();
  });
});
