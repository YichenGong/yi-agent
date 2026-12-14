/** @vitest-environment jsdom */
/**
 * `usePreviewState` 的还原 LIVE 契约。
 *
 * 关掉实验开关时 `App.tsx` 的迁移效应用 `preview.checkout(null)` 把工作区从历史
 * 快照还原到 LIVE——否则用户的文件永久卡在旧版本，而他连回到 LIVE 的按钮都没了。
 *
 * 这条路径必须在**开关已变假**之后仍然真正发出 `preview/checkout`：后端
 * `checkout_flag_off_rejects_rewind_but_allows_live` 明确「关着也允许回到 LIVE」，
 * 前端若在 `enabled=false` 时把 `checkout(null)` 一并拦掉，还原就静默失效。
 */
import { describe, it, expect, vi, afterEach } from "vitest";
import { renderHook, act, cleanup } from "@testing-library/react";
import { usePreviewState } from "./usePreviewState";
import {
  notifyPreviewSnapshotAdded,
  notifyPreviewTurnStarted,
  resetPreviewSnapshotListeners,
  resetPreviewTurnStartedListeners,
} from "../lib/previewBus";
import type { PreviewStep } from "../lib/preview";
import type { ProcessInfo } from "../lib/protocol";
import type { RpcClient } from "../lib/rpc";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  resetPreviewSnapshotListeners();
  resetPreviewTurnStartedListeners();
  sessionStorage.clear();
});

/**
 * React 19 的异步 `act` 用 `setImmediate` 推进队列；默认 fake timer 把
 * `setImmediate` 一并假掉，`await act()` 就永远等不到。这里只假真正的定时器。
 */
function useFakeTimers() {
  vi.useFakeTimers({
    toFake: ["setTimeout", "clearTimeout", "setInterval", "clearInterval"],
  });
}

function makeClient() {
  const request = vi.fn().mockResolvedValue({ checkout_step: null });
  return { client: { request } as unknown as RpcClient, request };
}

function step(n: number, over: Partial<PreviewStep> = {}): PreviewStep {
  return {
    step: n,
    turn_id: `turn-${n}`,
    timestamp_ms: n * 1000,
    files: [`src/file-${n}.ts`],
    summary: `step ${n}`,
    skipped: false,
    ...over,
  };
}

/** 手动控制 resolve 时机，用来模拟「RPC 还在路上」的窗口。 */
function deferred<T>() {
  let resolve!: (value: T) => void;
  const promise = new Promise<T>((res) => {
    resolve = res;
  });
  return { promise, resolve };
}

/** 所有用例都不需要探测地址：进程列表为空且身份稳定。 */
const NO_PROCESSES: ProcessInfo[] = [];

/**
 * 渲染 hook 并返回工具。
 *
 * `request` 必须在多次渲染之间保持同一身份——真实 App 传的是稳定的 `rpc`；
 * 若在 `renderHook` 回调里内联 `() => client`，`refreshTimeline` 的
 * `useCallback` 依赖每帧都变，拉时间轴的 effect 会无限重跑。
 */
function renderPreview(
  client: RpcClient,
  { threadId = "t1", enabled = true }: { threadId?: string | null; enabled?: boolean } = {},
) {
  const request = () => client;
  return renderHook(() =>
    usePreviewState({ request, threadId, processes: NO_PROCESSES, enabled }),
  );
}

/** 一个只回答 `preview/timeline` 与 `preview/checkout` 的 RPC 假实现。 */
function clientWith({
  steps = [],
  checkoutStepAtMount = null,
  onCheckout,
}: {
  steps?: PreviewStep[];
  checkoutStepAtMount?: number | null;
  onCheckout?: (step: number | null) => Promise<{ checkout_step: number | null }>;
}) {
  const request = vi.fn((method: string, params: unknown) => {
    if (method === "preview/timeline") {
      return Promise.resolve({ steps, checkout_step: checkoutStepAtMount });
    }
    if (method === "preview/checkout") {
      const step = (params as { step: number | null }).step;
      if (onCheckout) return onCheckout(step);
      return Promise.resolve({ checkout_step: step });
    }
    return Promise.resolve({});
  });
  return { client: { request } as unknown as RpcClient, request };
}

describe("usePreviewState — 关掉开关时还原 LIVE", () => {
  it("开关变为 false 后，checkout(null) 仍会发出 preview/checkout 还原到 LIVE", async () => {
    const { client, request } = makeClient();
    const { result, rerender } = renderHook(
      ({ enabled }: { enabled: boolean }) =>
        usePreviewState({
          request: () => client,
          threadId: "t1",
          processes: [],
          enabled,
        }),
      { initialProps: { enabled: true } },
    );

    // 开关此刻仍是开着的。
    expect(result.current).toBeTruthy();

    // 模拟 App 的迁移效应：开关先翻假，再调 checkout(null) 还原。
    rerender({ enabled: false });
    await act(async () => {
      await result.current.checkout(null);
    });

    const restoreCalls = request.mock.calls.filter(
      ([method, params]) =>
        method === "preview/checkout" &&
        (params as { step?: number | null }).step === null,
    );
    expect(restoreCalls.length).toBe(1);
  });

  it("开关关着时，倒带到历史步号（step 非 null）仍被拦下", async () => {
    const { client, request } = makeClient();
    const { result } = renderHook(() =>
      usePreviewState({
        request: () => client,
        threadId: "t1",
        processes: [],
        enabled: false,
      }),
    );

    await act(async () => {
      await result.current.checkout(3);
    });

    const rewindCalls = request.mock.calls.filter(
      ([method, params]) =>
        method === "preview/checkout" &&
        (params as { step?: number | null }).step === 3,
    );
    expect(rewindCalls.length).toBe(0);
  });
});

describe("usePreviewState — 防抖自动刷新", () => {
  it("reloads the iframe after checkout with 180ms debounce", async () => {
    useFakeTimers();
    const { client } = clientWith({ steps: [step(1), step(2)] });
    const { result } = renderPreview(client);
    await act(async () => {});

    await act(async () => {
      await result.current.checkout(1);
    });
    // 刚 checkout 完还没到防抖窗口：这 180ms 正是等本地打包器重新出产物。
    expect(result.current.reloadNonce).toBe(0);

    act(() => {
      vi.advanceTimersByTime(180);
    });
    expect(result.current.reloadNonce).toBe(1);

    // 窗口内连续两次 checkout 合并成一次刷新。
    await act(async () => {
      await result.current.checkout(1);
    });
    await act(async () => {
      await result.current.checkout(2);
    });
    expect(result.current.reloadNonce).toBe(1);
    act(() => {
      vi.advanceTimersByTime(180);
    });
    expect(result.current.reloadNonce).toBe(2);

    // 回到 LIVE 同样触发一次刷新（工作区被整体还原）。
    await act(async () => {
      await result.current.checkout(null);
    });
    act(() => {
      vi.advanceTimersByTime(180);
    });
    expect(result.current.reloadNonce).toBe(3);
  });

  it("auto-reloads on snapshotAdded in LIVE mode when autoReload is on, and skips when off or in replay", async () => {
    useFakeTimers();
    const { client } = clientWith({ steps: [step(1), step(2)] });
    const { result, unmount } = renderPreview(client);
    await act(async () => {});

    // 默认开启。
    expect(result.current.autoReload).toBe(true);

    // LIVE 态收到新快照 → 180ms 后刷新。
    await act(async () => {
      notifyPreviewSnapshotAdded({ threadId: "t1", step: step(1) });
    });
    expect(result.current.reloadNonce).toBe(0);
    act(() => {
      vi.advanceTimersByTime(180);
    });
    expect(result.current.reloadNonce).toBe(1);

    // 回放态：checkout 本身会刷新，但新快照不再触发自动刷新。
    await act(async () => {
      await result.current.checkout(1);
    });
    act(() => {
      vi.advanceTimersByTime(180);
    });
    expect(result.current.checkoutStep).toBe(1);
    expect(result.current.reloadNonce).toBe(2);
    await act(async () => {
      notifyPreviewSnapshotAdded({ threadId: "t1", step: step(2) });
    });
    act(() => {
      vi.advanceTimersByTime(180);
    });
    expect(result.current.reloadNonce).toBe(2);

    // 关掉开关后回到 LIVE：新快照不再刷新。
    act(() => {
      result.current.toggleAutoReload();
    });
    expect(result.current.autoReload).toBe(false);
    await act(async () => {
      await result.current.checkout(null);
    });
    act(() => {
      vi.advanceTimersByTime(180);
    });
    const baseline = result.current.reloadNonce;
    expect(baseline).toBe(3);

    await act(async () => {
      notifyPreviewSnapshotAdded({ threadId: "t1", step: step(3) });
    });
    act(() => {
      vi.advanceTimersByTime(180);
    });
    expect(result.current.reloadNonce).toBe(baseline);

    // 关掉自动刷新不该影响「用户主动 checkout 必须刷新」。
    await act(async () => {
      await result.current.checkout(1);
    });
    act(() => {
      vi.advanceTimersByTime(180);
    });
    expect(result.current.reloadNonce).toBe(baseline + 1);

    // 同一会话重新挂载：从 sessionStorage 恢复关闭状态。
    unmount();
    const again = renderPreview(client);
    await act(async () => {});
    expect(again.result.current.autoReload).toBe(false);
  });

  it("restarts playback from the first active step without racing when play() is clicked at the tail", async () => {
    useFakeTimers();
    const calls: {
      step: number | null;
      d: ReturnType<typeof deferred<{ checkout_step: number | null }>>;
    }[] = [];
    const { client, request } = clientWith({
      steps: [step(1), step(2)],
      checkoutStepAtMount: 2,
      onCheckout: (checkoutAt) => {
        const d = deferred<{ checkout_step: number | null }>();
        calls.push({ step: checkoutAt, d });
        return d.promise;
      },
    });
    const { result } = renderPreview(client);
    await act(async () => {});
    expect(result.current.checkoutStep).toBe(2);

    act(() => {
      result.current.play();
    });
    expect(result.current.playing).toBe(true);

    act(() => {
      vi.advanceTimersByTime(0);
    });
    // 第一条必须是从头重放的 step 1，而不是先 checkout(null) 再被尾部判定停下。
    expect(calls.map((c) => c.step)).toEqual([1]);

    await act(async () => {
      calls[0].d.resolve({ checkout_step: 1 });
    });
    expect(result.current.checkoutStep).toBe(1);
    expect(result.current.playing).toBe(true);

    // 间隔后继续走到下一步。
    act(() => {
      vi.advanceTimersByTime(1500);
    });
    expect(calls.map((c) => c.step)).toEqual([1, 2]);

    const checkoutParams = request.mock.calls
      .filter(([method]) => method === "preview/checkout")
      .map(([, params]) => params as { thread_id: string; step: number | null });
    expect(checkoutParams[0]).toEqual({ thread_id: "t1", step: 1 });
    // 全程没有出现过 checkout(null) 的竞态请求。
    expect(checkoutParams.some((p) => p.step === null)).toBe(false);
  });

  it("does not enter playing state when all steps are skipped", async () => {
    useFakeTimers();
    const { client, request } = clientWith({
      steps: [step(1, { skipped: true }), step(2, { skipped: true })],
    });
    const { result } = renderPreview(client);
    await act(async () => {});

    act(() => {
      result.current.play();
    });
    expect(result.current.playing).toBe(false);
    expect(
      request.mock.calls.filter(([method]) => method === "preview/checkout"),
    ).toHaveLength(0);
  });
});

describe("usePreviewState — 起轮即退出回放", () => {
  /**
   * 新一轮开始时，回放必须立刻停。
   *
   * 后端在 turn 运行期间拒绝倒带（`cannot rewind preview while a turn is
   * running`），若前端仍停在历史步号并继续自动回放，就会撞上一串 `invalid_params`
   * 错误，画面却一动不动。所以「起轮」这件事必须主动把状态机推回 LIVE，
   * 而不是等下一次 checkout 失败再收拾。
   */
  it("本会话起轮时立即停下自动回放并把 checkoutStep 归 null", async () => {
    useFakeTimers();
    const { client, request } = clientWith({
      steps: [step(1), step(2), step(3)],
      checkoutStepAtMount: 2,
    });
    const { result } = renderPreview(client);
    await act(async () => {});

    expect(result.current.checkoutStep).toBe(2);
    expect(result.current.playing).toBe(false);

    act(() => {
      result.current.play();
    });
    expect(result.current.playing).toBe(true);

    // 起轮：本会话的新 turn 开始。
    act(() => {
      notifyPreviewTurnStarted({ threadId: "t1" });
    });

    expect(result.current.playing).toBe(false);
    expect(result.current.checkoutStep).toBeNull();

    // 回放已停：推进计时器不该再发出任何倒带请求。
    const before = request.mock.calls.filter(([m]) => m === "preview/checkout").length;
    act(() => {
      vi.advanceTimersByTime(5000);
    });
    await act(async () => {});
    const after = request.mock.calls.filter(([m]) => m === "preview/checkout").length;
    expect(after).toBe(before);
  });

  it("别的会话起轮时不影响本会话的回放", async () => {
    useFakeTimers();
    const { client } = clientWith({
      steps: [step(1), step(2)],
      checkoutStepAtMount: 1,
    });
    const { result } = renderPreview(client);
    await act(async () => {});

    act(() => {
      result.current.play();
    });
    expect(result.current.playing).toBe(true);

    act(() => {
      notifyPreviewTurnStarted({ threadId: "other-thread" });
    });

    expect(result.current.playing).toBe(true);
    expect(result.current.checkoutStep).toBe(1);
  });
});
