/** @vitest-environment jsdom */
/**
 * 灵动岛入口的行为守卫（spec §2.3 / §4.2）：
 * 1. 隐藏态不挂 1Hz 定时器（空闲零唤醒）；
 * 2. 进入可见态时立即推进一次相对时间并对外观对账，不等第一个 1s tick；
 * 3. `ResizeObserver` 同一帧内的多次回调合并成一次 `island_resize`，
 *    卸载时撤掉挂起的帧；阶段切换的 layout effect 仍然同步直报。
 *
 * 为什么整份测入口组件而不是抽纯函数：这三条约束全部活在 effect 的挂载/清理
 * 生命周期里，只有真的把 `IslandRoot` 挂起来、用假时钟驱动，才能证明「隐藏态
 * 没有定时器」和「可见态第一帧就刷新」而不是证明某个 helper 的返回值。
 *
 * 注意 `island.tsx` 的 `lastSize` 是模块级变量（跨用例共享），所以每条断言
 * `island_resize` 的用例都用不同的高度，避免被去重守卫吞掉。
 */
import { act, cleanup, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi, type MockInstance } from "vitest";
import type { IslandModel } from "./lib/island/model";
import type { ScreenNotchInfo } from "./lib/island/notch";

const NOW = 1_700_000_000_000;

const EMPTY: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

const h = vi.hoisted(() => {
  const listeners = new Map<string, (event: { payload: unknown }) => void>();
  const resizes: Array<{ width: number; height: number }> = [];
  const reconcile = { calls: 0 };
  const state: { model: IslandModel; screen: ScreenNotchInfo } = {
    model: { awaiting: [], running: [], finished: [], finishedOverflow: 0 },
    screen: { hasNotch: false, notchWidth: 0, notchHeight: 0, screenWidth: 1512 },
  };
  return { listeners, resizes, reconcile, state };
});

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async (cmd: string, args?: Record<string, unknown>) => {
    if (cmd === "island_state") return h.state.model;
    if (cmd === "island_screen_info") return h.state.screen;
    if (cmd === "island_resize") {
      h.resizes.push({ width: Number(args?.width), height: Number(args?.height) });
      return undefined;
    }
    return undefined;
  }),
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (event: string, handler: (e: { payload: unknown }) => void) => {
    h.listeners.set(event, handler);
    return () => {
      h.listeners.delete(event);
    };
  }),
}));

// 只包一层计数，仍调真身：断言「进入可见态立刻对账」时希望真实的对账逻辑也跑过。
vi.mock("./lib/island/appearance", async (importOriginal) => {
  const actual = await importOriginal<typeof import("./lib/island/appearance")>();
  return {
    ...actual,
    reconcileAppearance: vi.fn((...args: Parameters<typeof actual.reconcileAppearance>) => {
      h.reconcile.calls += 1;
      return actual.reconcileAppearance(...args);
    }),
  };
});

import { IslandRoot } from "./island";

/** 可手动触发的 ResizeObserver：jsdom 没有布局，不会自己回调。 */
const observers: FakeResizeObserver[] = [];

class FakeResizeObserver {
  observe = vi.fn();
  disconnect = vi.fn();
  constructor(private readonly cb: ResizeObserverCallback) {
    observers.push(this);
  }
  trigger(): void {
    this.cb([], this as unknown as ResizeObserver);
  }
}

/**
 * 手工驱动的 rAF 队列。不依赖假定时器是否连同 `requestAnimationFrame` 一起
 * 接管，帧的冲刷点完全由用例决定，断言才确定。
 */
const frames = new Map<number, FrameRequestCallback>();
let nextFrameId = 1;

function stubManualAnimationFrame(): void {
  vi.stubGlobal("requestAnimationFrame", (cb: FrameRequestCallback) => {
    const id = nextFrameId;
    nextFrameId += 1;
    frames.set(id, cb);
    return id;
  });
  vi.stubGlobal("cancelAnimationFrame", (id: number) => {
    frames.delete(id);
  });
}

function flushFrame(): void {
  const pending = [...frames.values()];
  frames.clear();
  act(() => {
    for (const cb of pending) cb(0);
  });
}

function stubReducedMotion(): void {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query.includes("prefers-reduced-motion"),
    media: query,
    onchange: null,
    addListener: () => {},
    removeListener: () => {},
    addEventListener: () => {},
    removeEventListener: () => {},
    dispatchEvent: () => false,
  }));
}

/** 把挂起的微任务（listen/invoke 的 Promise）全部跑完。 */
async function flushMicrotasks(): Promise<void> {
  await act(async () => {
    for (let i = 0; i < 12; i += 1) await Promise.resolve();
  });
}

async function emit(event: string, payload: unknown): Promise<void> {
  const handler = h.listeners.get(event);
  if (!handler) throw new Error(`no listener registered for ${event}`);
  await act(async () => {
    handler({ payload });
    for (let i = 0; i < 6; i += 1) await Promise.resolve();
  });
}

function stubRootHeight(height: number): void {
  const root = document.getElementById("root");
  if (!root) throw new Error("missing #root");
  root.getBoundingClientRect = () =>
    ({
      x: 0,
      y: 0,
      left: 0,
      top: 0,
      right: 220,
      bottom: height,
      width: 220,
      height,
      toJSON: () => ({}),
    }) as DOMRect;
}

const finishedModel = (completedAt: number): IslandModel => ({
  awaiting: [],
  running: [],
  finished: [
    { slot: "local", threadId: "f1", title: "Done", outcome: "completed", completedAt },
  ],
  finishedOverflow: 0,
});

const runningModel: IslandModel = {
  awaiting: [],
  running: [{ slot: "local", threadId: "r1", title: "Running" }],
  finished: [],
  finishedOverflow: 0,
};

let intervalSpy: MockInstance<typeof setInterval>;

beforeEach(() => {
  vi.useFakeTimers();
  vi.setSystemTime(NOW);
  observers.length = 0;
  frames.clear();
  nextFrameId = 1;
  h.listeners.clear();
  h.resizes.length = 0;
  h.reconcile.calls = 0;
  h.state.model = EMPTY;
  h.state.screen = { hasNotch: false, notchWidth: 0, notchHeight: 0, screenWidth: 1512 };
  document.body.innerHTML = '<div id="root"></div>';
  vi.stubGlobal("ResizeObserver", FakeResizeObserver);
  intervalSpy = vi.spyOn(globalThis, "setInterval");
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function mountIsland() {
  const root = document.getElementById("root");
  if (!root) throw new Error("missing #root");
  const result = render(<IslandRoot />, { container: root });
  await flushMicrotasks();
  return result;
}

describe("island hidden-state timer pause", () => {
  it("does not schedule the 1Hz interval while hidden", async () => {
    await mountIsland();
    // 订阅就绪是前置条件：否则下面的「没定时器」可能只是组件没跑起来。
    expect(h.listeners.has("island://model")).toBe(true);

    const oneSecondIntervals = intervalSpy.mock.calls.filter(([, delay]) => delay === 1000);
    expect(oneSecondIntervals).toEqual([]);
    expect(vi.getTimerCount()).toBe(0);

    // 隐藏态推进 5 秒：零唤醒、零对账。
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(h.reconcile.calls).toBe(0);
    expect(vi.getTimerCount()).toBe(0);
  });

  it("refreshes time and appearance immediately when becoming visible", async () => {
    await mountIsland();

    // 隐藏期间过了 3 分钟。完成时间钉在挂载时刻：若进入可见态时不立刻
    // `setNow(Date.now())`，首帧会按挂载时的旧 `now` 算成「刚刚」。
    vi.setSystemTime(NOW + 180_000);
    await emit("island://model", finishedModel(NOW));

    // 没推进任何定时器：首帧文案就必须是 3 分钟前，对账也必须已经跑过一次。
    expect(screen.getByText(/3 (min ago|分钟前)/)).toBeTruthy();
    expect(h.reconcile.calls).toBeGreaterThanOrEqual(1);
    expect(
      intervalSpy.mock.calls.some(([, delay]) => delay === 1000),
      "a visible island must start its 1Hz interval",
    ).toBe(true);

    const callsRightAfterVisible = h.reconcile.calls;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(3000);
    });
    expect(
      h.reconcile.calls,
      "while visible the 1Hz tick keeps advancing time and reconciling appearance",
    ).toBeGreaterThan(callsRightAfterVisible);

    // 回到隐藏态：定时器必须停掉，时间推进不再触发对账。
    await emit("island://model", EMPTY);
    const callsAfterHide = h.reconcile.calls;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(h.reconcile.calls).toBe(callsAfterHide);
  });

  it("stops the interval when the island unmounts", async () => {
    const { unmount } = await mountIsland();
    await emit("island://model", finishedModel(NOW));
    expect(h.reconcile.calls).toBeGreaterThanOrEqual(1);

    unmount();
    const callsAfterUnmount = h.reconcile.calls;
    await act(async () => {
      await vi.advanceTimersByTimeAsync(5000);
    });
    expect(h.reconcile.calls).toBe(callsAfterUnmount);
  });
});

describe("island ResizeObserver rAF coalescing", () => {
  beforeEach(() => {
    stubManualAnimationFrame();
    stubReducedMotion();
  });

  it("coalesces same-frame observer callbacks into one resize report", async () => {
    stubRootHeight(244);
    await mountIsland();
    // 挂载期隐藏态的原生上报（含观察器首帧补报）不在本用例范围内，清掉只看
    // 阶段切换到可见之后的变化。
    h.resizes.length = 0;
    await emit("island://model", runningModel);

    // 收起态（无刘海 220 宽）的 layout effect 必须同步直报：不冲刷任何 rAF、也不
    // 挂起任何帧，就已经发出。
    expect(h.resizes).toContainEqual({ width: 220, height: 244 });
    expect(frames.size).toBe(0);

    const observer = observers[observers.length - 1];
    expect(observer).toBeTruthy();
    h.resizes.length = 0;
    stubRootHeight(260);

    // 同一帧里连来三次尺寸抖动：callbacks 只挂一帧，不立刻发 IPC。
    act(() => {
      observer.trigger();
      observer.trigger();
      observer.trigger();
    });
    expect(h.resizes).toEqual([]);
    expect(frames.size).toBe(1);

    flushFrame();
    expect(h.resizes, "three same-frame callbacks must collapse into one report").toEqual([
      { width: 220, height: 260 },
    ]);
    expect(frames.size).toBe(0);
  });

  it("cancels the pending observer frame on unmount", async () => {
    stubRootHeight(270);
    const { unmount } = await mountIsland();
    await emit("island://model", runningModel);
    h.resizes.length = 0;
    stubRootHeight(285);

    const observer = observers[observers.length - 1];
    act(() => {
      observer.trigger();
    });
    expect(frames.size).toBe(1);

    unmount();
    expect(frames.size, "unmount must cancelAnimationFrame the pending report").toBe(0);

    flushFrame();
    expect(h.resizes).toEqual([]);
  });
});

describe("island screen change handling", () => {
  it("resizes from no-notch compact width to notch compact width when HDMI disconnects", async () => {
    h.state.model = runningModel;
    h.state.screen = {
      hasNotch: false,
      notchWidth: 0,
      notchHeight: 0,
      screenWidth: 2560,
    };
    stubRootHeight(290);

    await mountIsland();
    expect(h.resizes[h.resizes.length - 1]).toEqual({ width: 220, height: 290 });

    // 模拟拔掉 HDMI：主屏切回 MacBook Pro 14" 刘海屏（1512, notchWidth=180, notchHeight=38）
    await emit("island://screen", {
      hasNotch: true,
      notchWidth: 180,
      notchHeight: 38,
      screenWidth: 1512,
    });
    await flushMicrotasks();

    // 有刘海收起宽 = notchWidth(180) + 2*wing(84) + 2*ear(10) = 368
    expect(h.resizes[h.resizes.length - 1]).toEqual({ width: 368, height: 290 });
  });

  it("still reports island_resize on screen change even when width and height are unchanged", async () => {
    h.state.model = runningModel;
    h.state.screen = {
      hasNotch: false,
      notchWidth: 0,
      notchHeight: 0,
      screenWidth: 2560,
    };
    stubRootHeight(295);

    await mountIsland();
    const countBefore = h.resizes.length;
    expect(h.resizes[h.resizes.length - 1]).toEqual({ width: 220, height: 295 });

    // 从 2560 无刘海屏切到 1440 无刘海屏：宽高仍是 220x295，但必须重报以触发重定位
    await emit("island://screen", {
      hasNotch: false,
      notchWidth: 0,
      notchHeight: 0,
      screenWidth: 1440,
    });
    await flushMicrotasks();

    expect(h.resizes.length).toBeGreaterThan(countBefore);
    expect(h.resizes[h.resizes.length - 1]).toEqual({ width: 220, height: 295 });
  });

  it("does not emit redundant 0x0 resize when screen changes while hidden", async () => {
    h.state.model = EMPTY;
    stubRootHeight(0);

    await mountIsland();
    const countBefore = h.resizes.length;

    await emit("island://screen", {
      hasNotch: true,
      notchWidth: 180,
      notchHeight: 38,
      screenWidth: 1512,
    });
    await flushMicrotasks();

    expect(h.resizes.length).toBe(countBefore);
  });
});
