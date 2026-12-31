import { describe, it, expect, vi, beforeEach, afterEach } from "vitest";
import type { RpcClient, ReverseRequestFrame } from "./rpc";
import {
  PeerRelayHub,
  PEER_MAX_AUTO_EXCHANGES,
  PEER_SLOT_LIST_TIMEOUT_MS,
  PEER_FORWARD_MESSAGE_METHOD,
  PEER_LIST_REMOTE_SESSIONS_METHOD,
  pairKey,
  type PeerRelayHostDeps,
  type PeerRelayRpc,
} from "./peerRelay";

/** 目标槽位 `peer/listSessions` 返回的一行（不含环境字段）。 */
type SlotRow = {
  thread_id: string;
  title: string;
  cwd: string;
  project: string;
  status: string;
  updated_at: number;
};

function slotRow(threadId: string, updatedAt: number): SlotRow {
  return {
    thread_id: threadId,
    title: `标题 ${threadId}`,
    cwd: `/work/${threadId}`,
    project: "proj",
    status: "idle",
    updated_at: updatedAt,
  };
}

type RequestHandler = (method: string, params: unknown) => Promise<unknown>;

/**
 * 一个假的槽位客户端：记录发出的请求，并允许用例像 app-server 一样驱动
 * 反向请求（`emitReverse`）。`respondRaw` 的结果留在 `responded` 里可断言。
 */
function fakeClient(handler: RequestHandler = async () => ({})) {
  const calls: Array<{ method: string; params: unknown }> = [];
  const handlers = new Map<string, Set<(request: ReverseRequestFrame) => void>>();
  const responded: Array<{ id: string; result: unknown }> = [];
  const client: PeerRelayRpc = {
    async request<T = unknown>(method: string, params: unknown): Promise<T> {
      calls.push({ method, params });
      return (await handler(method, params)) as T;
    },
    onReverseRequest(method, handler2) {
      const set = handlers.get(method) ?? new Set<(r: ReverseRequestFrame) => void>();
      set.add(handler2);
      handlers.set(method, set);
      return () => {
        set.delete(handler2);
      };
    },
    async respondRaw(id, result) {
      responded.push({ id, result });
    },
  };
  return {
    client,
    calls,
    responded,
    emitReverse: (method: string, id: string, params: unknown) => {
      for (const h of [...(handlers.get(method) ?? [])]) h({ id, method, params });
    },
    handlerCount: (method: string) => handlers.get(method)?.size ?? 0,
  };
}

/** 按槽位组装 `PeerRelayHostDeps`，标签缺省即槽位名。 */
function makeDeps(
  clients: Record<string, ReturnType<typeof fakeClient>>,
  labels: Record<string, string> = {},
  connected?: string[],
): PeerRelayHostDeps {
  return {
    getClient: (slot) => clients[slot]?.client,
    listConnectedSlots: () => connected ?? Object.keys(clients),
    labelOf: (slot) => labels[slot] ?? slot,
  };
}

describe("PeerRelayHub", () => {
  beforeEach(() => {
    vi.useFakeTimers();
  });
  afterEach(() => {
    vi.useRealTimers();
  });

  it("fans out to every connected slot except the source, tags environment, sorts desc, and skips rejected/timed-out slots", async () => {
    const local = fakeClient(async () => ({ sessions: [slotRow("source-should-not-appear", 999)] }));
    const a = fakeClient(async () => ({ sessions: [slotRow("t-a1", 100), slotRow("t-a2", 500)] }));
    const b = fakeClient(async () => ({ sessions: [slotRow("t-b1", 300)] }));
    // 超时槽位：永不 resolve，且超时之后才 reject —— 断言中继吞掉了这个拒绝
    // （否则会以 unhandled rejection 形式炸掉整个用例）。
    let rejectLate: (error: Error) => void = () => {};
    const c = fakeClient(
      () =>
        new Promise<unknown>((_, reject) => {
          rejectLate = reject;
        }),
    );
    // 旧版本远端：没有 `peer/listSessions`。
    const d = fakeClient(async () => {
      throw new Error("Method not found: peer/listSessions");
    });

    const hub = new PeerRelayHub(
      makeDeps(
        { local, a, b, c, d },
        { local: "本机", a: "GPU 服务器", b: "训练机", c: "卡住的机器", d: "旧版本" },
      ),
    );

    const pending = hub.handleListRemoteSessions("local", { limit: 10 });
    await vi.advanceTimersByTimeAsync(PEER_SLOT_LIST_TIMEOUT_MS);
    const result = await pending;

    expect(result.sessions.map((s) => s.thread_id)).toEqual(["t-a2", "t-b1", "t-a1"]);
    // environment / environment_label 由 Hub 附加，行内原有字段原样保留。
    expect(result.sessions[0]).toEqual({
      environment: "a",
      environment_label: "GPU 服务器",
      ...slotRow("t-a2", 500),
    });
    expect(result.sessions[1].environment).toBe("b");
    expect(result.sessions[1].environment_label).toBe("训练机");

    // 源槽位绝不被查询。
    expect(local.calls).toHaveLength(0);
    // 每个其它已连接槽位各查一次，且只查 `peer/listSessions`。
    expect(a.calls).toEqual([{ method: "peer/listSessions", params: { limit: 10 } }]);
    expect(b.calls).toHaveLength(1);
    expect(c.calls).toHaveLength(1);
    expect(d.calls).toHaveLength(1);

    // 超时之后迟到的拒绝不得变成 unhandled rejection。
    rejectLate(new Error("late failure"));
    await vi.advanceTimersByTimeAsync(1);
  });

  it("keeps fan-out parallel: one hung slot does not delay the others", async () => {
    const a = fakeClient(async () => ({ sessions: [slotRow("t-a1", 1)] }));
    let rejectSlow: (error: Error) => void = () => {};
    const slow = fakeClient(
      () =>
        new Promise<unknown>((_, reject) => {
          rejectSlow = reject;
        }),
    );
    const hub = new PeerRelayHub(makeDeps({ a, slow }));
    // 快槽位在 100ms 就该回来，慢槽位必须被 3 秒超时砍掉，两者并行不串行。
    const pending = hub.handleListRemoteSessions("local", { limit: 5 });
    await vi.advanceTimersByTimeAsync(1);
    expect(a.calls).toHaveLength(1);
    await vi.advanceTimersByTimeAsync(PEER_SLOT_LIST_TIMEOUT_MS);
    expect((await pending).sessions.map((s) => s.thread_id)).toEqual(["t-a1"]);
    rejectSlow(new Error("late"));
    await vi.advanceTimersByTimeAsync(1);
  });

  it("slices the merged rows to limit", async () => {
    const a = fakeClient(async () => ({ sessions: [slotRow("t-a1", 100), slotRow("t-a2", 500)] }));
    const b = fakeClient(async () => ({ sessions: [slotRow("t-b1", 300), slotRow("t-b2", 400)] }));
    const hub = new PeerRelayHub(makeDeps({ a, b }));
    const result = await hub.handleListRemoteSessions("local", { limit: 2 });
    expect(result.sessions.map((s) => s.thread_id)).toEqual(["t-a2", "t-b2"]);
  });

  it("filters candidate slots by environment substring on slot id or label, case-insensitively", async () => {
    const gpu = fakeClient(async () => ({ sessions: [slotRow("t-gpu", 10)] }));
    const trainer = fakeClient(async () => ({ sessions: [slotRow("t-train", 20)] }));
    const office = fakeClient(async () => ({ sessions: [slotRow("t-office", 30)] }));
    const hub = new PeerRelayHub(
      makeDeps(
        { gpu: gpu, trainer, office },
        { gpu: "GPU 服务器", trainer: "训练机", office: "Office Mac" },
      ),
    );

    // 命中槽位 id。
    const byId = await hub.handleListRemoteSessions("local", { environment: "GPU", limit: 10 });
    expect(byId.sessions.map((s) => s.thread_id)).toEqual(["t-gpu"]);
    expect(trainer.calls).toHaveLength(0);
    expect(office.calls).toHaveLength(0);

    // 命中槽位标签（大小写不敏感）。
    const byLabel = await hub.handleListRemoteSessions("local", { environment: "office", limit: 10 });
    expect(byLabel.sessions.map((s) => s.thread_id)).toEqual(["t-office"]);

    // 命中标签里的中文子串。
    const byChineseLabel = await hub.handleListRemoteSessions("local", { environment: "训练", limit: 10 });
    expect(byChineseLabel.sessions.map((s) => s.thread_id)).toEqual(["t-train"]);
    expect(gpu.calls).toHaveLength(1); // 只有第一次（按 id 命中的那次）查过
  });

  it("returns an explicit offline error immediately when the target slot is not connected", async () => {
    const local = fakeClient(async () => ({}));
    // 目标有客户端但不在已连接列表里：同样视为未连接（§6.2 按 connected 状态收敛）。
    const stale = fakeClient(async () => ({}));
    const hub = new PeerRelayHub(
      makeDeps({ local, stale }, { local: "本机" }, ["local"]),
    );

    const missing = await hub.handleForwardMessage("local", {
      from_thread_id: "thread-A",
      from_title: "前端调整",
      from_project: "web",
      to_environment: "prod-gpu",
      to_thread_id: "thread-X",
      message: "在吗？",
    });
    expect(missing).toEqual({
      ok: false,
      error: '目标环境 "prod-gpu" 未连接，请先在桌面端连接后再重试。',
    });

    const notConnected = await hub.handleForwardMessage("local", {
      from_thread_id: "thread-A",
      to_environment: "stale",
      to_thread_id: "thread-X",
      message: "在吗？",
    });
    expect(notConnected.ok).toBe(false);
    // 立即返回：没有任何投递请求发出，也没有等待计时器。
    expect(local.calls).toHaveLength(0);
    expect(stale.calls).toHaveLength(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("injects authoritative from_environment identity and forwards to the target slot's peer/deliverMessage", async () => {
    const local = fakeClient(async () => ({}));
    const target = fakeClient(async () => ({ receipt: "消息已投递到会话 thread-xyz" }));
    const hub = new PeerRelayHub(
      makeDeps({ local, "prod-gpu": target }, { local: "本机", "prod-gpu": "GPU 服务器" }),
    );

    // 请求参数里带伪造的来源字段：中继层必须无视它，用权威的 sourceSlot 覆盖。
    const result = await hub.handleForwardMessage("local", {
      from_thread_id: "thread-abc",
      from_title: "前端调整",
      from_project: "web",
      to_environment: "prod-gpu",
      to_thread_id: "thread-xyz",
      message: "接口字段改好了吗？",
      from_environment: "spoofed-env",
      from_environment_label: "伪造标签",
    } as Parameters<PeerRelayHub["handleForwardMessage"]>[1]);

    expect(result).toEqual({ ok: true, receipt: "消息已投递到会话 thread-xyz" });
    expect(target.calls).toEqual([
      {
        method: "peer/deliverMessage",
        params: {
          from_environment: "local",
          from_environment_label: "本机",
          from_thread_id: "thread-abc",
          from_title: "前端调整",
          from_project: "web",
          to_thread_id: "thread-xyz",
          message: "接口字段改好了吗？",
        },
      },
    ]);
    expect(local.calls).toHaveLength(0);
  });

  it("caps the unordered pair at 6 exchanges across A -> B and B -> A, and allows again after resetThread", async () => {
    const local = fakeClient(async (method) => {
      if (method === "peer/deliverMessage") return { receipt: "ok" };
      return {};
    });
    const gpu = fakeClient(async (method) => {
      if (method === "peer/deliverMessage") return { receipt: "ok" };
      return {};
    });
    const hub = new PeerRelayHub(makeDeps({ local, gpu }, { local: "本机", gpu: "GPU 服务器" }));

    const ab = () =>
      hub.handleForwardMessage("local", {
        from_thread_id: "thread-A",
        from_title: "A",
        from_project: "web",
        to_environment: "gpu",
        to_thread_id: "thread-B",
        message: "ping",
      });
    const ba = () =>
      hub.handleForwardMessage("gpu", {
        from_thread_id: "thread-B",
        from_title: "B",
        from_project: "train",
        to_environment: "local",
        to_thread_id: "thread-A",
        message: "pong",
      });

    // 3 次 A -> B 与 3 次 B -> A 共享同一个计数器（无序对）。
    for (let i = 0; i < 3; i += 1) {
      expect(await ab()).toEqual({ ok: true, receipt: "ok" });
      expect(await ba()).toEqual({ ok: true, receipt: "ok" });
    }
    const callsBefore = gpu.calls.length + local.calls.length;

    const capError =
      "已达到与目标会话的连续自动交互上限（6 次），为防止循环已暂停自动投递，请等待用户介入。";
    expect(await ab()).toEqual({ ok: false, error: capError });
    expect(await ba()).toEqual({ ok: false, error: capError });
    // 被熔断拦截时不发投递请求。
    expect(gpu.calls.length + local.calls.length).toBe(callsBefore);

    // 另一对会话的计数独立存在，resetThread 不得波及。
    for (let i = 0; i < PEER_MAX_AUTO_EXCHANGES; i += 1) {
      const res = await hub.handleForwardMessage("local", {
        from_thread_id: "thread-other",
        from_title: "other",
        from_project: "web",
        to_environment: "gpu",
        to_thread_id: "thread-B",
        message: "ping",
      });
      expect(res.ok).toBe(true);
    }

    // 用户介入（发消息 / 删会话）后重置这对会话：只删包含 `local:thread-A` 的对。
    hub.resetThread("local", "thread-A");
    expect(await ab()).toEqual({ ok: true, receipt: "ok" });
    expect(
      await hub.handleForwardMessage("local", {
        from_thread_id: "thread-other",
        from_title: "other",
        from_project: "web",
        to_environment: "gpu",
        to_thread_id: "thread-B",
        message: "ping",
      }),
    ).toEqual({ ok: false, error: capError });
    // 重置后计数从 1 重新开始：再 5 次成功，第 7 次再次被拦截。
    for (let i = 0; i < 5; i += 1) {
      expect(await ab()).toEqual({ ok: true, receipt: "ok" });
    }
    expect(await ab()).toEqual({ ok: false, error: capError });
  });

  it("does not increment the anti-loop counter when delivery fails", async () => {
    const local = fakeClient(async () => ({}));
    let attempt = 0;
    const gpu = fakeClient(async () => {
      attempt += 1;
      if (attempt <= 7) throw new Error("目标会话不存在或已被删除");
      return { receipt: "ok" };
    });
    const hub = new PeerRelayHub(makeDeps({ local, gpu }, { local: "本机", gpu: "GPU 服务器" }));

    const send = () =>
      hub.handleForwardMessage("local", {
        from_thread_id: "thread-A",
        from_title: "A",
        from_project: "web",
        to_environment: "gpu",
        to_thread_id: "thread-B",
        message: "ping",
      });

    // 7 次失败：一次都不计数，因此都返回投递错误而不是熔断错误。
    for (let i = 0; i < 7; i += 1) {
      expect(await send()).toEqual({ ok: false, error: "目标会话不存在或已被删除" });
    }

    // 失败之后计数仍为 0：还有完整的 6 次额度。
    for (let i = 0; i < PEER_MAX_AUTO_EXCHANGES; i += 1) {
      expect(await send()).toEqual({ ok: true, receipt: "ok" });
    }
    const delivered = attempt;
    expect(await send()).toEqual({
      ok: false,
      error:
        "已达到与目标会话的连续自动交互上限（6 次），为防止循环已暂停自动投递，请等待用户介入。",
    });
    // 被熔断拦下的尝试没有发到目标槽位（7 次失败 + 6 次成功 = 13 次触达目标）。
    expect(attempt).toBe(delivered);
    expect(attempt).toBe(7 + PEER_MAX_AUTO_EXCHANGES);
  });

  it("caps concurrent forwards at 6 too (the reservation is atomic across the await)", async () => {
    const local = fakeClient(async () => ({}));
    const pendingResolvers: Array<() => void> = [];
    const gpu = fakeClient(
      () =>
        new Promise<unknown>((resolve) => {
          pendingResolvers.push(() => resolve({ receipt: "ok" }));
        }),
    );
    const hub = new PeerRelayHub(makeDeps({ local, gpu }, { local: "本机", gpu: "GPU 服务器" }));
    const capError =
      "已达到与目标会话的连续自动交互上限（6 次），为防止循环已暂停自动投递，请等待用户介入。";

    // 10 条并发投递：若「检查后等待、成功才 +1」，10 条都会读到 count=0 而全部放行。
    const sends = Array.from({ length: 10 }, () =>
      hub.handleForwardMessage("local", {
        from_thread_id: "thread-A",
        from_title: "A",
        from_project: "web",
        to_environment: "gpu",
        to_thread_id: "thread-B",
        message: "ping",
      }),
    );
    // 只有 6 条真的发出去了，其余 4 条当场熔断。
    expect(pendingResolvers).toHaveLength(PEER_MAX_AUTO_EXCHANGES);
    for (const resolve of pendingResolvers) resolve();
    const results = await Promise.all(sends);
    expect(results.filter((r) => r.ok)).toHaveLength(PEER_MAX_AUTO_EXCHANGES);
    expect(results.filter((r) => !r.ok && r.error === capError)).toHaveLength(4);
  });

  it("resetThread matches the endpoint exactly (thread-1 does not clear thread-10)", async () => {
    const local = fakeClient(async () => ({}));
    const gpu = fakeClient(async (method) => (method === "peer/deliverMessage" ? { receipt: "ok" } : {}));
    const hub = new PeerRelayHub(makeDeps({ local, gpu }, { local: "本机", gpu: "GPU 服务器" }));

    const fill = async (fromThread: string) => {
      for (let i = 0; i < PEER_MAX_AUTO_EXCHANGES; i += 1) {
        const res = await hub.handleForwardMessage("local", {
          from_thread_id: fromThread,
          from_title: fromThread,
          from_project: "web",
          to_environment: "gpu",
          to_thread_id: "thread-B",
          message: "ping",
        });
        expect(res.ok).toBe(true);
      }
    };
    await fill("thread-1");
    await fill("thread-10");

    hub.resetThread("local", "thread-1");
    const one = await hub.handleForwardMessage("local", {
      from_thread_id: "thread-1",
      to_environment: "gpu",
      to_thread_id: "thread-B",
      message: "ping",
    });
    expect(one.ok).toBe(true);
    const ten = await hub.handleForwardMessage("local", {
      from_thread_id: "thread-10",
      to_environment: "gpu",
      to_thread_id: "thread-B",
      message: "ping",
    });
    expect(ten.ok).toBe(false);
  });

  it("pairKey is order-independent", () => {
    expect(pairKey("local:thread-A", "gpu:thread-B")).toBe(pairKey("gpu:thread-B", "local:thread-A"));
    expect(pairKey("local:thread-A", "gpu:thread-B")).not.toBe(
      pairKey("local:thread-A", "gpu:thread-C"),
    );
  });
});

describe("PeerRelayHub.attachSlot", () => {
  it("answers peer reverse requests via respondRaw and stops after unsubscribe", async () => {
    const calls: Array<{ method: string; params: unknown }> = [];
    const gpu = fakeClient(async (method) => {
      calls.push({ method, params: undefined });
      if (method === "peer/listSessions") return { sessions: [slotRow("t-gpu", 42)] };
      return { receipt: "消息已投递到会话 thread-B" };
    });
    const local = fakeClient(async () => ({}));
    const hub = new PeerRelayHub(makeDeps({ local, gpu }, { local: "本机", gpu: "GPU 服务器" }));

    const detach = hub.attachSlot("local", local.client);
    expect(local.handlerCount(PEER_LIST_REMOTE_SESSIONS_METHOD)).toBe(1);
    expect(local.handlerCount(PEER_FORWARD_MESSAGE_METHOD)).toBe(1);

    // 本地 app-server 索要远端会话：Hub 扇出后原路回帧。
    local.emitReverse(PEER_LIST_REMOTE_SESSIONS_METHOD, "peer-req-1", { limit: 5 });
    await vi.waitFor(() => expect(local.responded).toHaveLength(1));
    expect(local.responded[0]).toEqual({
      id: "peer-req-1",
      result: {
        sessions: [
          {
            environment: "gpu",
            environment_label: "GPU 服务器",
            ...slotRow("t-gpu", 42),
          },
        ],
      },
    });

    // 本地 app-server 请求转发：Hub 投递成功后把 `{ ok: true, receipt }` 回帧。
    local.emitReverse(PEER_FORWARD_MESSAGE_METHOD, "peer-req-2", {
      from_thread_id: "thread-A",
      from_title: "前端调整",
      from_project: "web",
      to_environment: "gpu",
      to_thread_id: "thread-B",
      message: "在吗？",
    });
    await vi.waitFor(() => expect(local.responded).toHaveLength(2));
    expect(local.responded[1]).toEqual({
      id: "peer-req-2",
      result: { ok: true, receipt: "消息已投递到会话 thread-B" },
    });

    // 业务失败也必须回帧（`{ ok: false, error }`），否则 app-server 的 oneshot 悬挂到超时。
    local.emitReverse(PEER_FORWARD_MESSAGE_METHOD, "peer-req-3", {
      from_thread_id: "thread-A",
      to_environment: "gone",
      to_thread_id: "thread-B",
      message: "在吗？",
    });
    await vi.waitFor(() => expect(local.responded).toHaveLength(3));
    expect(local.responded[2]).toEqual({
      id: "peer-req-3",
      result: { ok: false, error: '目标环境 "gone" 未连接，请先在桌面端连接后再重试。' },
    });

    // 取消订阅后不再有任何回帧。
    detach();
    expect(local.handlerCount(PEER_LIST_REMOTE_SESSIONS_METHOD)).toBe(0);
    expect(local.handlerCount(PEER_FORWARD_MESSAGE_METHOD)).toBe(0);
    local.emitReverse(PEER_LIST_REMOTE_SESSIONS_METHOD, "peer-req-4", { limit: 5 });
    await Promise.resolve();
    expect(local.responded).toHaveLength(3);
  });

  it("still answers with a degraded payload when the fan-out itself throws", async () => {
    const local = fakeClient(async () => ({}));
    const hub = new PeerRelayHub({
      getClient: () => local.client,
      listConnectedSlots: () => {
        // 依赖注入侧抛错：中继不得让 app-server 的请求悬挂。
        throw new Error("registry exploded");
      },
      labelOf: (slot) => slot,
    });
    hub.attachSlot("local", local.client);
    local.emitReverse(PEER_LIST_REMOTE_SESSIONS_METHOD, "peer-req-9", { limit: 5 });
    await vi.waitFor(() => expect(local.responded).toHaveLength(1));
    expect(local.responded[0]).toEqual({ id: "peer-req-9", result: { sessions: [] } });
  });

  it("attaching the same client twice keeps exactly one registration per method", async () => {
    const local = fakeClient(async () => ({}));
    const hub = new PeerRelayHub(makeDeps({ local }));
    const first = hub.attachSlot("local", local.client);
    const second = hub.attachSlot("local", local.client);
    expect(local.handlerCount(PEER_LIST_REMOTE_SESSIONS_METHOD)).toBe(1);
    expect(local.handlerCount(PEER_FORWARD_MESSAGE_METHOD)).toBe(1);

    local.emitReverse(PEER_LIST_REMOTE_SESSIONS_METHOD, "peer-req-7", { limit: 5 });
    await vi.waitFor(() => expect(local.responded).toHaveLength(1));
    await Promise.resolve();
    // 回帧一次而不是两次（重复回帧会被发起方当成协议错误）。
    expect(local.responded).toHaveLength(1);

    // 两次拿到的取消订阅都能摘干净，且重复调用无害。
    first();
    second();
    expect(local.handlerCount(PEER_LIST_REMOTE_SESSIONS_METHOD)).toBe(0);
    expect(local.handlerCount(PEER_FORWARD_MESSAGE_METHOD)).toBe(0);
  });

  it("a real RpcClient satisfies PeerRelayRpc (Task 4 surface stays compatible)", () => {
    // 编译期验证：真实 RpcClient 可直接传给 attachSlot；运行时只检查函数存在。
    const accept = (client: RpcClient) => new PeerRelayHub({ getClient: () => client, listConnectedSlots: () => [], labelOf: (s) => s }).attachSlot("local", client);
    expect(typeof accept).toBe("function");
  });
});
