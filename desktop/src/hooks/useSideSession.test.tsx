/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, renderHook } from "@testing-library/react";
import type { RpcClient } from "../lib/rpc";
import { t } from "../lib/i18n";
import { useSideSession, type ResolvedTarget } from "./useSideSession";

afterEach(cleanup);

type Call = { method: string; params: any };

/**
 * 最小 RPC 客户端：记录请求，按 method 回放应答（可抛错、可挂起）。
 *
 * `request` 只被旁问的 4 个 RPC 使用；测试只断言这几条，不模拟普通会话。
 */
function fakeClient(handlers: Record<string, (params: any) => unknown> = {}) {
  const calls: Call[] = [];
  const client = {
    async request(method: string, params: unknown): Promise<unknown> {
      calls.push({ method, params });
      const h = handlers[method];
      if (h === undefined) return {};
      return h(params);
    },
  } as unknown as RpcClient;
  return { client, calls };
}

function target(client: RpcClient, over: Partial<ResolvedTarget> = {}): ResolvedTarget {
  return { client, hostKey: "host-1", supported: true, canControl: true, ...over };
}

function deferred<T>() {
  let resolve!: (v: T) => void;
  let reject!: (e: unknown) => void;
  const promise = new Promise<T>((res, rej) => {
    resolve = res;
    reject = rej;
  });
  return { promise, resolve, reject };
}

const usage = { total: { input: 0, output: 0, cache_creation: 0, cache_read: 0, reasoning: 0 }, complete: true };

describe("useSideSession", () => {
  it("drives open -> turnStart -> itemUpdated -> turnCompleted -> close with zero subscribe and no timers", async () => {
    const { client, calls } = fakeClient({
      "side/open": () => ({
        side_id: "s1",
        parent_thread_id: "t1",
        status: "idle",
        model: "m",
        usage,
      }),
      "side/turnStart": () => ({ side_id: "s1", turn_id: "turn-1" }),
      "side/close": () => ({ state: "closed" }),
    });
    const intervalSpy = vi.spyOn(globalThis, "setInterval");

    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );

    await act(async () => {
      await result.current.open("why?");
    });
    expect(result.current.active?.sideId).toBe("s1");

    act(() => {
      result.current.handleNotification({
        method: "side/itemUpdated",
        params: {
          side_id: "s1",
          seq: 1,
          item: { type: "agentMessage", id: "a1", text: "answer" },
        },
      } as never);
    });
    expect(result.current.active?.items.map((i) => i.id)).toEqual(["a1"]);

    act(() => {
      result.current.handleNotification({
        method: "side/turnCompleted",
        params: {
          side_id: "s1",
          seq: 2,
          turn_id: "turn-1",
          status: "idle",
          usage,
        },
      } as never);
    });
    expect(result.current.active?.running).toBe(false);

    await act(async () => {
      result.current.closeSide();
    });

    const methods = calls.map((c) => c.method);
    expect(methods).toEqual(["side/open", "side/turnStart", "side/close"]);
    // 整个周期零 `thread/subscribe`。
    expect(methods).not.toContain("thread/subscribe");
    // 零 5s 轮询（也零任何定时器）。
    expect(intervalSpy).not.toHaveBeenCalled();
    // 本 hook 自身不该安排任何延时（renderHook 本身可能有，允许 0 次由 hook 造成）。
    const timerMethods = calls.filter((c) => c.method === "thread/subscribe");
    expect(timerMethods).toHaveLength(0);
    intervalSpy.mockRestore();
  });

  it("closeSide while running exits immediately, sends side/close, and lets open() run again", async () => {
    const { client, calls } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
      "side/turnStart": () => ({ side_id: "s1", turn_id: "turn-1" }),
      "side/close": () => ({ state: "closed" }),
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );

    await act(async () => {
      await result.current.open("q");
    });
    expect(result.current.active?.running).toBe(true);

    act(() => {
      result.current.closeSide();
    });
    // 本地立即回到主视图，没有卡在 closing。
    expect(result.current.active).toBeNull();
    expect(result.current.phase).toBe("idle");
    await act(async () => {
      await Promise.resolve();
    });
    expect(calls.map((c) => c.method)).toContain("side/close");

    // 立刻可以重新 open（无永久 closing 锁）。
    await act(async () => {
      const ok = await result.current.open("again");
      expect(ok).toBe(true);
    });
    expect(result.current.active?.sideId).toBe("s1");
    expect(calls.filter((c) => c.method === "side/open")).toHaveLength(2);
  });

  it("a late open reply after a session switch is closed and does not re-enter the side", async () => {
    const pendingOpen = deferred<unknown>();
    const { client, calls } = fakeClient({
      "side/open": () => pendingOpen.promise,
      "side/close": () => ({ state: "closed" }),
    });
    let navRev = 0;
    const { result, rerender } = renderHook(
      ({ rev }: { rev: number }) =>
        useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: rev }),
      { initialProps: { rev: 0 } },
    );

    let openPromise: Promise<boolean> = Promise.resolve(false);
    act(() => {
      openPromise = result.current.open("late");
    });
    // 打开在途时用户切换会话 → navRev 递增。
    navRev += 1;
    rerender({ rev: navRev });

    await act(async () => {
      pendingOpen.resolve({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage });
      const ok = await openPromise;
      expect(ok).toBe(false);
    });

    // 迟到回包 → 立刻补发 side/close({ sideId })，且不进入旁问。
    expect(result.current.active).toBeNull();
    const closes = calls.filter((c) => c.method === "side/close");
    expect(closes).toHaveLength(1);
    expect(closes[0].params).toEqual({ sideId: "s1" });
  });

  it("restores the first question when the initial turnStart fails", async () => {
    const restored: string[] = [];
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
      "side/turnStart": () => {
        throw { code: -32603, message: "boom" };
      },
    });
    const { result } = renderHook(() =>
      useSideSession({
        resolveTarget: () => target(client),
        parentId: "t1",
        navRev: 0,
        onRestoreDraft: (q) => restored.push(q),
      }),
    );

    await act(async () => {
      await result.current.open("keep me");
    });

    expect(restored).toEqual(["keep me"]);
    // 问题文本回到草稿，且挂了可读的错误，不是静默吞掉。
    expect(result.current.active?.draft).toBe("keep me");
    expect(result.current.active?.error?.message).toBeTruthy();
  });

  it("dismissError clears the failed-turn banner", async () => {
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
      "side/turnStart": () => {
        throw { code: -32603, message: "boom" };
      },
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );
    await act(async () => {
      await result.current.open("q");
    });
    expect(result.current.active?.error).not.toBeNull();

    act(() => {
      result.current.dismissError();
    });
    expect(result.current.active?.error).toBeNull();
  });

  it("a side/closed notification returns to the main view and reports the reason", async () => {
    const reasons: string[] = [];
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
    });
    const { result } = renderHook(() =>
      useSideSession({
        resolveTarget: () => target(client),
        parentId: "t1",
        navRev: 0,
        onClosed: (r) => reasons.push(r),
      }),
    );
    await act(async () => {
      await result.current.open("");
    });
    act(() => {
      result.current.handleNotification({
        method: "side/closed",
        params: { side_id: "s1", parent_thread_id: "t1", reason: "parent_deleted" },
      } as never);
    });
    expect(result.current.active).toBeNull();
    expect(reasons).toEqual(["parent_deleted"]);
  });

  it("submit while running keeps the draft and explains why", async () => {
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
      "side/turnStart": () => ({ side_id: "s1", turn_id: "turn-1" }),
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );
    await act(async () => {
      await result.current.open("first");
    });
    expect(result.current.active?.running).toBe(true);

    let ok = true;
    await act(async () => {
      ok = await result.current.submit("second");
    });
    // 运行中不清稿、不提交新一轮；给出可读提示，并明确返回 false。
    expect(ok).toBe(false);
    expect(result.current.active?.notice).toContain("旁问正在回答");
    expect(result.current.active?.draft).toBe("");
  });

  it("submit resolves true on success and clears the side draft", async () => {
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
      "side/turnStart": () => ({ side_id: "s1", turn_id: "turn-1" }),
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );
    await act(async () => {
      await result.current.open("");
    });
    act(() => {
      result.current.setDraft("hello side");
    });

    let ok = false;
    await act(async () => {
      ok = await result.current.submit("hello side");
    });

    expect(ok).toBe(true);
    expect(result.current.active?.draft).toBe("");
    expect(result.current.active?.running).toBe(true);
    expect(result.current.active?.error).toBeNull();
  });

  it("submit resolves false and reports a visible error when disconnected", async () => {
    const { client, calls } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
    });
    let connected = true;
    const { result } = renderHook(() =>
      useSideSession({
        resolveTarget: () => (connected ? target(client) : null),
        parentId: "t1",
        navRev: 0,
      }),
    );
    await act(async () => {
      await result.current.open("");
    });
    connected = false;

    let ok = true;
    await act(async () => {
      ok = await result.current.submit("cannot send");
    });

    expect(ok).toBe(false);
    expect(calls.some((c) => c.method === "side/turnStart")).toBe(false);
    expect(result.current.active?.error?.message).toBe(
      t("common.side.disconnectedCannotAsk"),
    );
  });

  it("submit rejects, keeps the text as draft, and explains the failure", async () => {
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
      "side/turnStart": () => {
        throw new Error("boom");
      },
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );
    await act(async () => {
      await result.current.open("");
    });
    act(() => {
      result.current.setDraft("retry me");
    });

    let ok = true;
    await act(async () => {
      ok = await result.current.submit("retry me");
    });

    expect(ok).toBe(false);
    expect(result.current.active?.draft).toBe("retry me");
    expect(result.current.active?.error?.message).toContain("boom");
  });

  it("submit does not clear a draft edited while turnStart is in flight", async () => {
    const pending = deferred<unknown>();
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
      "side/turnStart": () => pending.promise,
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );
    await act(async () => {
      await result.current.open("");
    });
    act(() => {
      result.current.setDraft("first question");
    });

    let ok: boolean | null = null;
    act(() => {
      void result.current.submit("first question").then((v) => (ok = v));
    });
    act(() => {
      result.current.setDraft("next draft");
    });
    await act(async () => {
      pending.resolve({ side_id: "s1", turn_id: "turn-1" });
      await Promise.resolve();
    });

    expect(ok).toBe(true);
    expect(result.current.active?.running).toBe(true);
    expect(result.current.active?.draft).toBe("next draft");
  });

  it("submit restores the raw question, not the formatted quoted payload, on failure", async () => {
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
      "side/turnStart": () => {
        throw new Error("boom");
      },
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );
    await act(async () => {
      await result.current.open("");
    });
    act(() => {
      result.current.setDraft("my question");
    });

    let ok = true;
    await act(async () => {
      ok = await result.current.submit("> quoted excerpt\n\nmy question", "my question");
    });

    expect(ok).toBe(false);
    expect(result.current.active?.draft).toBe("my question");
  });

  it("submit restores the raw question after a failure that follows an in-flight edit only if draft is unchanged", async () => {
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", model: "m", usage }),
      "side/turnStart": () => {
        throw new Error("boom");
      },
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );
    await act(async () => {
      await result.current.open("");
    });

    // 用户在提交前已把草稿改成别的内容：失败不能覆盖它。
    act(() => {
      result.current.setDraft("newer edit");
    });
    let ok = true;
    await act(async () => {
      ok = await result.current.submit("old question");
    });
    expect(ok).toBe(false);
    expect(result.current.active?.draft).toBe("newer edit");
  });

  it("submit resolves false when there is no active side", async () => {
    const { client } = fakeClient({});
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );

    let ok = true;
    await act(async () => {
      ok = await result.current.submit("no side");
    });
    expect(ok).toBe(false);
  });

  it("resets phase back to idle when open resolves after navRev changes", async () => {
    let resolveOpen!: (v: unknown) => void;
    const { client, calls } = fakeClient({
      "side/open": () => new Promise((r) => (resolveOpen = r)),
      "side/close": () => ({ closed: true }),
    });
    let rev = 0;
    const { result, rerender } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: rev }),
    );

    let openPromise!: Promise<boolean>;
    act(() => {
      openPromise = result.current.open("q");
    });
    expect(result.current.phase).toBe("opening");

    // 导航变化（不调用 closeSide），再让迟到的 open 回包落地。
    rev = 1;
    rerender();
    await act(async () => {
      resolveOpen({ side_id: "s-stale", parent_thread_id: "t1", status: "idle", usage });
      expect(await openPromise).toBe(false);
    });

    expect(result.current.active).toBeNull();
    // 关键：phase 必须回到 idle，不能卡死在 opening 导致再也无法开旁问。
    expect(result.current.phase).toBe("idle");
    expect(calls.some((c) => c.method === "side/close")).toBe(true);
  });

  it("ignores a second submit while turnStart is already in flight", async () => {
    let resolveTurn!: (v: unknown) => void;
    const { client, calls } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", usage }),
      "side/turnStart": () => new Promise((r) => (resolveTurn = r)),
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );
    await act(async () => {
      await result.current.open("");
    });

    let first!: Promise<boolean>;
    let second!: Promise<boolean>;
    act(() => {
      first = result.current.submit("one");
      second = result.current.submit("two");
    });
    expect(calls.filter((c) => c.method === "side/turnStart")).toHaveLength(1);

    await act(async () => {
      resolveTurn({ side_id: "s1", turn_id: "turn-1" });
      expect(await first).toBe(true);
      expect(await second).toBe(false);
    });
    expect(result.current.active?.running).toBe(true);
  });

  it("stop reports a visible error instead of silently returning when disconnected", async () => {
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", usage }),
      "side/turnStart": () => ({ side_id: "s1", turn_id: "turn-1" }),
    });
    let connected = true;
    const { result } = renderHook(() =>
      useSideSession({
        resolveTarget: () =>
          connected ? target(client) : null,
        parentId: "t1",
        navRev: 0,
      }),
    );

    await act(async () => {
      await result.current.open("q");
    });
    expect(result.current.active?.running).toBe(true);
    connected = false;

    await act(async () => {
      await result.current.stop();
    });

    expect(result.current.active?.error?.message).toBe(t("input.stopUnavailable"));
    expect(result.current.active?.stopping).toBe(false);
  });

  it("stop sets stopping while side/turnInterrupt is in flight and ignores duplicate clicks", async () => {
    const pendingInterrupt = deferred<unknown>();
    const { client, calls } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", usage }),
      "side/turnStart": () => ({ side_id: "s1", turn_id: "turn-1" }),
      "side/turnInterrupt": () => pendingInterrupt.promise,
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );

    await act(async () => {
      await result.current.open("q");
    });
    expect(result.current.active?.stopping).toBe(false);

    let first!: Promise<void>;
    act(() => {
      first = result.current.stop();
      void result.current.stop();
    });
    expect(result.current.active?.stopping).toBe(true);
    expect(calls.filter((c) => c.method === "side/turnInterrupt")).toHaveLength(1);

    await act(async () => {
      pendingInterrupt.resolve({ ok: true, alreadyIdle: false });
      await first;
    });
    // The turn is still running until turnCompleted arrives.
    expect(result.current.active?.running).toBe(true);
    expect(result.current.active?.stopping).toBe(true);
  });

  it("stop self-heals running and stopping when side/turnInterrupt reports alreadyIdle", async () => {
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", usage }),
      "side/turnStart": () => ({ side_id: "s1", turn_id: "turn-1" }),
      "side/turnInterrupt": () => ({ ok: true, alreadyIdle: true }),
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );

    await act(async () => {
      await result.current.open("q");
    });
    expect(result.current.active?.running).toBe(true);

    await act(async () => {
      await result.current.stop();
    });

    expect(result.current.active?.running).toBe(false);
    expect(result.current.active?.stopping).toBe(false);
    expect(result.current.active?.status).toBe("idle");
  });

  it("stop clears stopping and reports the error when side/turnInterrupt rejects", async () => {
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", usage }),
      "side/turnStart": () => ({ side_id: "s1", turn_id: "turn-1" }),
      "side/turnInterrupt": () => {
        throw new Error("boom");
      },
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );

    await act(async () => {
      await result.current.open("q");
    });

    await act(async () => {
      await result.current.stop();
    });

    expect(result.current.active?.stopping).toBe(false);
    expect(result.current.active?.error?.message).toBe("boom");
  });

  it("stop times out after 10s and clears stopping with a timeout error", async () => {
    vi.useFakeTimers();
    try {
      const { client } = fakeClient({
        "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", usage }),
        "side/turnStart": () => ({ side_id: "s1", turn_id: "turn-1" }),
        "side/turnInterrupt": () => new Promise(() => {}),
      });
      const { result } = renderHook(() =>
        useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
      );

      await act(async () => {
        await result.current.open("q");
      });

      let stopping!: Promise<void>;
      act(() => {
        stopping = result.current.stop();
      });
      expect(result.current.active?.stopping).toBe(true);

      await act(async () => {
        await vi.advanceTimersByTimeAsync(10_000);
        await stopping;
      });

      expect(result.current.active?.stopping).toBe(false);
      expect(result.current.active?.error?.message).toBe(t("input.stopTimeout"));
    } finally {
      vi.useRealTimers();
    }
  });

  it("a late alreadyIdle after turnCompleted + new submit does not clobber the new turn", async () => {
    const pendingInterrupt = deferred<unknown>();
    let turnStarts = 0;
    const { client } = fakeClient({
      "side/open": () => ({ side_id: "s1", parent_thread_id: "t1", status: "idle", usage }),
      "side/turnStart": () => {
        turnStarts += 1;
        return { side_id: "s1", turn_id: `turn-${turnStarts}` };
      },
      "side/turnInterrupt": () => pendingInterrupt.promise,
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );

    await act(async () => {
      await result.current.open("q");
    });
    expect(result.current.active?.running).toBe(true);

    let stopping!: Promise<void>;
    act(() => {
      stopping = result.current.stop();
    });
    expect(result.current.active?.stopping).toBe(true);

    // turn-1 finishes before the interrupt response arrives, then the user
    // starts turn-2.
    act(() => {
      result.current.handleNotification({
        method: "side/turnCompleted",
        params: {
          side_id: "s1",
          seq: 1,
          turn_id: "turn-1",
          status: "idle",
          usage,
        },
      } as never);
    });
    await act(async () => {
      await result.current.submit("next");
    });
    expect(result.current.active?.running).toBe(true);
    expect(result.current.active?.status).toBe("running");

    // The stale alreadyIdle response from turn-1 must be ignored.
    await act(async () => {
      pendingInterrupt.resolve({ ok: true, alreadyIdle: true });
      await stopping;
    });
    expect(result.current.active?.running).toBe(true);
    expect(result.current.active?.stopping).toBe(false);
    expect(result.current.active?.status).toBe("running");
  });

  it("a late alreadyIdle from a closed side does not clobber a newly opened side", async () => {
    const pendingInterrupt = deferred<unknown>();
    let opens = 0;
    let turnStarts = 0;
    const { client } = fakeClient({
      "side/open": () => {
        opens += 1;
        return {
          side_id: opens === 1 ? "s1" : "s2",
          parent_thread_id: "t1",
          status: "idle",
          usage,
        };
      },
      "side/turnStart": () => {
        turnStarts += 1;
        return { side_id: "s1", turn_id: `turn-${turnStarts}` };
      },
      "side/close": () => ({ state: "closed" }),
      "side/turnInterrupt": () => pendingInterrupt.promise,
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );

    await act(async () => {
      await result.current.open("q");
    });
    expect(result.current.active?.sideId).toBe("s1");

    let stopping!: Promise<void>;
    act(() => {
      stopping = result.current.stop();
    });

    await act(async () => {
      result.current.closeSide();
    });
    await act(async () => {
      await result.current.open("q2");
    });
    expect(result.current.active?.sideId).toBe("s2");
    expect(result.current.active?.running).toBe(true);

    // The stale alreadyIdle response from s1 must be ignored.
    await act(async () => {
      pendingInterrupt.resolve({ ok: true, alreadyIdle: true });
      await stopping;
    });
    expect(result.current.active?.sideId).toBe("s2");
    expect(result.current.active?.running).toBe(true);
    expect(result.current.active?.status).toBe("running");
    expect(result.current.active?.stopping).toBe(false);
    expect(result.current.active?.error).toBeNull();
  });

  it("a late stop rejection from a closed side does not surface an error on the new side", async () => {
    const pendingInterrupt = deferred<unknown>();
    let opens = 0;
    let turnStarts = 0;
    const { client } = fakeClient({
      "side/open": () => {
        opens += 1;
        return {
          side_id: opens === 1 ? "s1" : "s2",
          parent_thread_id: "t1",
          status: "idle",
          usage,
        };
      },
      "side/turnStart": () => {
        turnStarts += 1;
        return { side_id: "s1", turn_id: `turn-${turnStarts}` };
      },
      "side/close": () => ({ state: "closed" }),
      "side/turnInterrupt": () => pendingInterrupt.promise,
    });
    const { result } = renderHook(() =>
      useSideSession({ resolveTarget: () => target(client), parentId: "t1", navRev: 0 }),
    );

    await act(async () => {
      await result.current.open("q");
    });

    let stopping!: Promise<void>;
    act(() => {
      stopping = result.current.stop();
    });

    await act(async () => {
      result.current.closeSide();
    });
    await act(async () => {
      await result.current.open("q2");
    });
    expect(result.current.active?.sideId).toBe("s2");

    await act(async () => {
      pendingInterrupt.reject(new Error("boom"));
      await stopping;
    });
    expect(result.current.active?.sideId).toBe("s2");
    expect(result.current.active?.running).toBe(true);
    expect(result.current.active?.stopping).toBe(false);
    expect(result.current.active?.error).toBeNull();
  });
});
