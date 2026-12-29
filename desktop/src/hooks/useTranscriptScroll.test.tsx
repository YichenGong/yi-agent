/** @vitest-environment jsdom */
import { act, renderHook } from "@testing-library/react";
import { describe, expect, it, vi } from "vitest";
import { useTranscriptScroll } from "./useTranscriptScroll";

/**
 * `useTranscriptScroll` 的 DOM 接线层判别性测试。
 *
 * 纯决策逻辑在 `lib/transcriptScroll.test.ts`；这里只钉那些**只有在真实事件流
 * 下才暴露**的问题：程序化写入的回声、监听是否真的注册、owner 是否稳定。
 */

interface Metrics {
  scrollHeight: number;
  clientHeight: number;
  scrollTop: number;
}

/**
 * 挂载滚动容器并装上可读写的滚动度量（jsdom 没有布局引擎）。
 *
 * **先装度量、再挂 ref**：真实浏览器里容器的尺寸本就先于任何监听存在。反过来
 * 的话，监听注册那一刻读到的是空几何（`maxTop = 0`），「是否贴底」会被算成
 * true，所有跟随意图的断言都会失去判别力。
 */
function mount(
  api: { ref: (el: HTMLDivElement | null) => void },
  init: Omit<Metrics, "scrollTop"> & { scrollTop?: number },
): { el: HTMLDivElement; state: Metrics } {
  const el = document.createElement("div");
  document.body.appendChild(el);
  const state: Metrics = {
    scrollHeight: init.scrollHeight,
    clientHeight: init.clientHeight,
    scrollTop: init.scrollTop ?? 0,
  };
  Object.defineProperty(el, "scrollHeight", { configurable: true, get: () => state.scrollHeight });
  Object.defineProperty(el, "clientHeight", { configurable: true, get: () => state.clientHeight });
  Object.defineProperty(el, "scrollTop", {
    configurable: true,
    get: () => state.scrollTop,
    set: (v: number) => {
      // 浏览器会 clamp 到 [0, maxTop]。
      state.scrollTop = Math.max(0, Math.min(v, state.scrollHeight - state.clientHeight));
    },
  });
  act(() => {
    api.ref(el);
  });
  return { el, state };
}

const scroll = (el: HTMLElement) => {
  act(() => {
    el.dispatchEvent(new Event("scroll"));
  });
};

describe("useTranscriptScroll: 监听确实注册了", () => {
  it("用户滚离底部后不再跟随", () => {
    // 回归：`ref` 是 callback ref，首帧渲染时节点在 `useEffect` 之后才挂上。
    // effect 只依赖 `ownerKey` 的话，监听与观察器永远不会注册，`scroll` 事件
    // 拿不到、`followingIntent` 停在初始值 true —— 用户上翻历史完全不生效，
    // 每个 delta 都把人拽回底部。
    const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "t1" }));
    const { el, state } = mount(result.current, {
      scrollHeight: 3000,
      clientHeight: 400,
      scrollTop: 2600, // 贴底
    });
    expect(result.current.isFollowing()).toBe(true);

    act(() => {
      state.scrollTop = 1500; // 用户上翻
    });
    scroll(el);

    expect(result.current.isFollowing()).toBe(false);
  });
});

describe("useTranscriptScroll: 自身写入的回声", () => {
  it("程序化写入触发的 scroll 事件不被读成用户接管", () => {
    // 真实浏览器在写完 `scrollTop` 之后会异步派发 scroll，且可能派发多次。
    // 若把它读成用户滚动，`acceptUserScroll` 会清掉阅读锚点，此后锚点上方内容
    // 长高就再也没人纠回原位。这里验证：写到非底部位置后紧接的回声不改变意图。
    const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "t1" }));
    const { el, state } = mount(result.current, {
      scrollHeight: 3000,
      clientHeight: 400,
      scrollTop: 2600,
    });

    // 一次真实程序化写入（`planLayout` 之外的唯一入口）。
    act(() => {
      result.current.scrollToBottom(); // 贴底：位置不变、意图不变
    });
    state.scrollHeight = 5000;
    state.scrollTop = 4600;
    scroll(el);

    // 回声没有把「跟随」误判成其他状态，也没有反过来把用户意图改掉。
    expect(result.current.isFollowing()).toBe(true);
  });
});

describe("useTranscriptScroll: owner 稳定性", () => {
  it("ownerKey 不变时保留已放弃的跟随意图", () => {
    // `ownerKey` 曾经拼进 `textVersion` / `structuralVersion`：流式每个 delta、
    // 每次追加 item 都会换 key，协调器随之重建，`followingIntent` 复位成 true。
    // 用户上翻历史后，只要还有东西流进来就会被判成「在跟随」并拽回底部。
    const { result, rerender } = renderHook(
      ({ key }: { key: string }) => useTranscriptScroll({ ownerKey: key }),
      { initialProps: { key: "t1" } },
    );
    mount(result.current, { scrollHeight: 3000, clientHeight: 400, scrollTop: 500 });

    act(() => {
      result.current.releaseFollow();
    });
    expect(result.current.isFollowing()).toBe(false);

    // 内容继续增长：owner 仍是 t1，协调器不能被重建。
    rerender({ key: "t1" });

    expect(result.current.isFollowing()).toBe(false);
  });

  it("换会话时重建，不继承上一条的跟随意图", () => {
    const { result, rerender } = renderHook(
      ({ key }: { key: string }) => useTranscriptScroll({ ownerKey: key }),
      { initialProps: { key: "t1" } },
    );
    mount(result.current, { scrollHeight: 3000, clientHeight: 400, scrollTop: 500 });

    act(() => {
      result.current.releaseFollow();
    });
    expect(result.current.isFollowing()).toBe(false);

    rerender({ key: "t2" });
    // 新会话默认跟随（冷会话打开时落在最新内容上，除非有入场锚点）。
    expect(result.current.isFollowing()).toBe(true);
  });
});

describe("useTranscriptScroll: 贴底 O(1) 快路径", () => {
  it("仍在跟随且无锚点时 planLayout 不逐行读几何；放弃跟随后恢复完整测量", () => {
    const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "t1" }));
    const { el, state } = mount(result.current, {
      scrollHeight: 6000,
      clientHeight: 400,
      scrollTop: 5600,
    });
    const rectSpy = vi.spyOn(Element.prototype, "getBoundingClientRect");
    for (const id of ["m-100", "m-101", "m-102"]) {
      const row = document.createElement("div");
      row.dataset.itemId = id;
      el.appendChild(row);
    }

    rectSpy.mockClear();
    act(() => {
      result.current.planLayout();
    });
    // 跟随中不需要任何锚点几何：不逐行测量（只读 scrollHeight/scrollTop）。
    expect(rectSpy).not.toHaveBeenCalled();
    expect(state.scrollTop).toBe(5600);

    // 放弃跟随（用户在阅读）：之后必须回到完整几何路径，才能做锚点位移纠正。
    act(() => {
      result.current.releaseFollow();
    });
    rectSpy.mockClear();
    act(() => {
      result.current.planLayout();
    });
    expect(rectSpy.mock.calls.length).toBeGreaterThanOrEqual(4);
    rectSpy.mockRestore();
  });
});

describe("useTranscriptScroll: 上滑防颤抖与 ResizeObserver 增量观察", () => {
  it("用户上滑后再执行 planLayout（无上方位移）不得把 scrollTop 拽回旧位置", () => {
    const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "t1" }));
    const { el, state } = mount(result.current, {
      scrollHeight: 6000,
      clientHeight: 400,
      scrollTop: 5000,
    });
    // 给容器放两条带几何坐标的消息行（jsdom 下手动 mock getBoundingClientRect）。
    el.getBoundingClientRect = () =>
      ({ top: 0, bottom: 400, left: 0, right: 600, width: 600, height: 400 }) as DOMRect;
    const row = document.createElement("div");
    row.dataset.itemId = "m-100";
    row.getBoundingClientRect = () =>
      ({
        top: 4990 - state.scrollTop,
        bottom: 5090 - state.scrollTop,
        left: 0,
        right: 600,
        width: 600,
        height: 100,
      }) as DOMRect;
    el.appendChild(row);

    // 建立初始非贴底状态和 lastLayout(scrollTop=5000)。
    act(() => {
      result.current.releaseFollow();
      result.current.planLayout();
    });
    expect(state.scrollTop).toBe(5000);

    // 用户向上滑动 80px 到 4920。
    act(() => {
      state.scrollTop = 4920;
    });
    scroll(el);

    // 紧接着一次 planLayout（例如渲染/观察器触发），内容未位移，不能把用户拽回 5000。
    let written: number | null = null;
    act(() => {
      written = result.current.planLayout();
    });
    expect(written).toBeNull();
    expect(state.scrollTop).toBe(4920);
  });

  it("重渲染时 ResizeObserver 不全量 disconnect/re-observe，且忽略初始基线回调", () => {
    const origRO = globalThis.ResizeObserver;
    const origRAF = globalThis.requestAnimationFrame;
    const observeCalls: Element[] = [];
    const unobserveCalls: Element[] = [];
    let disconnectCount = 0;
    let roCallback: ResizeObserverCallback | null = null;

    class FakeRO implements ResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        roCallback = cb;
      }
      observe(target: Element) {
        observeCalls.push(target);
        // 模拟浏览器规范：每次 observe 都会触发一次初始回调。
        roCallback?.(
          [
            {
              target,
              contentRect: { height: 100, width: 600 } as DOMRectReadOnly,
            } as unknown as ResizeObserverEntry,
          ],
          this,
        );
      }
      unobserve(target: Element) {
        unobserveCalls.push(target);
      }
      disconnect() {
        disconnectCount += 1;
      }
    }

    let layoutChangeCount = 0;
    globalThis.ResizeObserver = FakeRO;
    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      cb(0);
      return 1;
    }) as typeof requestAnimationFrame;

    try {
      const { result, rerender } = renderHook(
        ({ tick }: { tick: number }) => {
          void tick;
          return useTranscriptScroll({
            ownerKey: "t1",
            onLayoutChange: () => {
              layoutChangeCount += 1;
            },
          });
        },
        { initialProps: { tick: 0 } },
      );

      const { el } = mount(result.current, {
        scrollHeight: 3000,
        clientHeight: 400,
        scrollTop: 500,
      });
      const row = document.createElement("div");
      row.dataset.itemId = "m-1";
      el.appendChild(row);

      // 第一次渲染让新行进入观察集合。
      rerender({ tick: 1 });
      const observeAfterFirst = observeCalls.length;
      const disconnectAfterFirst = disconnectCount;
      // 首次 observe 只是建立基线，不应触发 onLayoutChange。
      expect(layoutChangeCount).toBe(0);

      // 节点集合不变的普通重渲染：不应 disconnect，也不应重复 observe 已有节点。
      rerender({ tick: 2 });
      expect(disconnectCount).toBe(disconnectAfterFirst);
      expect(observeCalls.length).toBe(observeAfterFirst);
      expect(layoutChangeCount).toBe(0);

      // 当行高度真实变化（例如图片迟到/工具卡展开）时，必须触发 onLayoutChange。
      act(() => {
        roCallback?.(
          [
            {
              target: row,
              contentRect: { height: 240, width: 600 } as DOMRectReadOnly,
            } as unknown as ResizeObserverEntry,
          ],
          {} as ResizeObserver,
        );
      });
      expect(layoutChangeCount).toBe(1);

      // 卸载行后应 unobserve 而不是全量 disconnect。
      row.remove();
      rerender({ tick: 3 });
      expect(unobserveCalls).toContain(row);
      expect(disconnectCount).toBe(disconnectAfterFirst);
    } finally {
      globalThis.ResizeObserver = origRO;
      globalThis.requestAnimationFrame = origRAF;
    }
  });

  it("传入 windowSignature 时仅签名变化才同步观察集合（纯文本重渲染不重扫 DOM）", () => {
    const origRO = globalThis.ResizeObserver;
    const origRAF = globalThis.requestAnimationFrame;
    const observeCalls: Element[] = [];
    let roCallback: ResizeObserverCallback | null = null;
    class FakeRO implements ResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        roCallback = cb;
      }
      observe(target: Element) {
        observeCalls.push(target);
        roCallback?.(
          [
            {
              target,
              contentRect: { height: 100, width: 600 } as DOMRectReadOnly,
            } as unknown as ResizeObserverEntry,
          ],
          this,
        );
      }
      unobserve() {}
      disconnect() {}
    }
    globalThis.ResizeObserver = FakeRO;
    globalThis.requestAnimationFrame = ((cb: FrameRequestCallback) => {
      cb(0);
      return 1;
    }) as typeof requestAnimationFrame;

    try {
      const { result, rerender } = renderHook(
        ({
          textVersion,
          structuralVersion,
        }: {
          textVersion: number;
          structuralVersion: number;
        }) => {
          void textVersion;
          return useTranscriptScroll({
            ownerKey: "t1",
            windowSignature: ["t1", 0, 10, structuralVersion],
          });
        },
        { initialProps: { textVersion: 0, structuralVersion: 1 } },
      );
      const { el } = mount(result.current, {
        scrollHeight: 3000,
        clientHeight: 400,
        scrollTop: 500,
      });
      const row = document.createElement("div");
      row.dataset.itemId = "m-1";
      el.appendChild(row);

      // 纯文本 delta：textVersion 变、窗口签名不变 → 不重扫 DOM，新行不被 observe。
      rerender({ textVersion: 1, structuralVersion: 1 });
      rerender({ textVersion: 2, structuralVersion: 1 });
      expect(observeCalls).not.toContain(row);

      // 结构变化（签名变）→ 同步观察集合，新行被 observe。
      rerender({ textVersion: 3, structuralVersion: 2 });
      expect(observeCalls).toContain(row);

      // 之后再次纯文本重渲染：又挂载的新行不重扫，直到下次签名变化。
      const row2 = document.createElement("div");
      row2.dataset.itemId = "m-2";
      el.appendChild(row2);
      rerender({ textVersion: 4, structuralVersion: 2 });
      expect(observeCalls).not.toContain(row2);
      rerender({ textVersion: 5, structuralVersion: 3 });
      expect(observeCalls).toContain(row2);
    } finally {
      globalThis.ResizeObserver = origRO;
      globalThis.requestAnimationFrame = origRAF;
    }
  });

  it("流式重绘与触控板滑动竞态（holdAnchor 后 scrollTop 移动且未先派发 scroll）绝不回拉", () => {
    const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "t1" }));
    const { el, state } = mount(result.current, {
      scrollHeight: 6000,
      clientHeight: 400,
      scrollTop: 5000,
    });
    el.getBoundingClientRect = () =>
      ({ top: 0, bottom: 400, left: 0, right: 600, width: 600, height: 400 }) as DOMRect;
    let rowContentTop = 4990;
    const row = document.createElement("div");
    row.dataset.itemId = "m-100";
    row.getBoundingClientRect = () =>
      ({
        top: rowContentTop - state.scrollTop,
        bottom: rowContentTop + 100 - state.scrollTop,
        left: 0,
        right: 600,
        width: 600,
        height: 100,
      }) as DOMRect;
    el.appendChild(row);

    // 1) 建立非贴底状态与阅读锚点（模拟 ChatView capture() 传入锚点坐标）。
    act(() => {
      result.current.releaseFollow();
      result.current.holdAnchor({ itemId: "m-100", offset: -10 }, rowContentTop);
      result.current.planLayout();
    });
    expect(state.scrollTop).toBe(5000);

    // 2) 触控板继续上滑到 4910，但 scroll 事件尚未派发前，流式回复在下方追加内容并触发 planLayout。
    let written: number | null = null;
    act(() => {
      state.scrollHeight = 6120;
      state.scrollTop = 4910;
      written = result.current.planLayout();
    });
    expect(written).toBeNull();
    expect(state.scrollTop).toBe(4910);

    // 3) 随后上方真实增高 200px（rowContentTop 从 4990 变成 5190）：应从 4910 补偿到 5110。
    act(() => {
      rowContentTop = 5190;
      state.scrollHeight = 6320;
      written = result.current.planLayout();
    });
    expect(written).toBe(5110);
    expect(state.scrollTop).toBe(5110);
  });

  it("holdAnchor 传入的锚点坐标就是基线：随后上方增高当帧补偿，不多等一帧", () => {
    // 判别性：`lastLayout` 里没有这条消息（采集时它还没挂载），所以只传 `anchor` 的
    // `holdAnchor` 建不出基线。若 hook 吞掉了 `anchorTop`，第一次 `planLayout` 只能
    // 「建基线」并返回 null，视口会滞后一帧；透传则当帧就按真实位移补偿。
    const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "t1" }));
    const { el, state } = mount(result.current, {
      scrollHeight: 6000,
      clientHeight: 400,
      scrollTop: 5000,
    });
    el.getBoundingClientRect = () =>
      ({ top: 0, bottom: 400, left: 0, right: 600, width: 600, height: 400 }) as DOMRect;

    // 1) 还没有任何消息行时先落一份几何：它的 positions 是空的。
    act(() => {
      result.current.releaseFollow();
      result.current.planLayout();
    });
    expect(state.scrollTop).toBe(5000);

    // 2) capture() 在 m-100 内容坐标 5190 时持锚点（调用方已量出该坐标）。
    act(() => {
      state.scrollTop = 4910;
      result.current.holdAnchor({ itemId: "m-100", offset: -280 }, 5190);
    });
    expect(state.scrollTop).toBe(4910);

    // 3) 锚点上方真实增高 200px（5190 -> 5390）后立刻 planLayout：应补偿到 5110。
    const row = document.createElement("div");
    row.dataset.itemId = "m-100";
    row.getBoundingClientRect = () =>
      ({
        top: 5390 - state.scrollTop,
        bottom: 5490 - state.scrollTop,
        left: 0,
        right: 600,
        width: 600,
        height: 100,
      }) as DOMRect;
    el.appendChild(row);
    let written: number | null = null;
    act(() => {
      state.scrollHeight = 6320;
      written = result.current.planLayout();
    });
    expect(written).toBe(5110);
    expect(state.scrollTop).toBe(5110);
  });
});

describe("useTranscriptScroll: 平滑回到底部", () => {
  it("走原生 smooth scrollTo，动画中途向下的 scroll 事件不打断，到底后恢复跟随", () => {
    const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "smooth-1" }));
    const { el, state } = mount(result.current, {
      scrollHeight: 2000,
      clientHeight: 500,
      scrollTop: 200,
    });
    scroll(el);
    expect(result.current.isFollowing()).toBe(false);

    const scrollToSpy = vi.fn();
    el.scrollTo = scrollToSpy as unknown as typeof el.scrollTo;

    act(() => {
      result.current.scrollToBottom({ smooth: true });
    });

    expect(scrollToSpy).toHaveBeenCalledWith({ top: 2000, behavior: "smooth" });

    // 动画推进中的向下 scroll 事件不该被读成用户接管。
    state.scrollTop = 900;
    scroll(el);
    // 平滑动画未结束前，planLayout 不得覆写 scrollTop。
    let written: number | null = 0;
    act(() => {
      written = result.current.planLayout();
    });
    expect(written).toBeNull();
    expect(state.scrollTop).toBe(900);

    // 到达底部 -> 恢复跟随。
    state.scrollTop = 1500;
    scroll(el);
    expect(result.current.isFollowing()).toBe(true);
  });

  it("动画中途用户用滚轮向上滚动时立即取消平滑滚动，控制权交还用户", () => {
    // 判别性：仅断言 `isFollowing() === false` / `planLayout() === null` 无法证明取消
    // 生效——非跟随状态启动动画时它们本就是这两个值。真正的判据是 650ms 保险丝定时器：
    // 取消必须把它一并清掉，否则超时收尾会把位置写到底部并恢复跟随。
    vi.useFakeTimers();
    try {
      const onUserScroll = vi.fn();
      const { result } = renderHook(() =>
        useTranscriptScroll({ ownerKey: "smooth-interrupt", onUserScroll }),
      );
      const { el, state } = mount(result.current, {
        scrollHeight: 2000,
        clientHeight: 500,
        scrollTop: 200,
      });
      scroll(el);
      expect(result.current.isFollowing()).toBe(false);

      const scrollToSpy = vi.fn();
      el.scrollTo = scrollToSpy as unknown as typeof el.scrollTo;
      act(() => {
        result.current.scrollToBottom({ smooth: true });
      });
      expect(scrollToSpy).toHaveBeenCalledWith({ top: 2000, behavior: "smooth" });

      // 动画向下推进到 800（位置只向下走，只有 wheel 监听能取消动画）。
      state.scrollTop = 800;
      scroll(el);
      onUserScroll.mockClear();

      // 用户向上滚轮。
      act(() => {
        el.dispatchEvent(new WheelEvent("wheel", { deltaY: -40 }));
      });
      // 越过保险丝：若 wheel 没有取消并清掉定时器，这里会被瞬时写到底部。
      act(() => {
        vi.advanceTimersByTime(700);
      });
      expect(state.scrollTop).toBe(800);
      expect(result.current.isFollowing()).toBe(false);

      // 取消后用户位置不被任何后续布局计划拽回底部，且真实滚动被交还给外层。
      state.scrollTop = 720;
      scroll(el);
      expect(onUserScroll).toHaveBeenCalled();
      expect(result.current.isFollowing()).toBe(false);
      let written: number | null = 0;
      act(() => {
        written = result.current.planLayout();
      });
      expect(written).toBeNull();
      expect(state.scrollTop).toBe(720);

      // 第二条路径：没有 wheel、位置直接向上（键盘/拖滚动条）也必须取消并清掉定时器。
      onUserScroll.mockClear();
      act(() => {
        result.current.scrollToBottom({ smooth: true });
      });
      state.scrollTop = 640;
      scroll(el);
      act(() => {
        vi.advanceTimersByTime(700);
      });
      expect(onUserScroll).toHaveBeenCalled();
      expect(state.scrollTop).toBe(640);
      expect(result.current.isFollowing()).toBe(false);
    } finally {
      vi.useRealTimers();
    }
  });

  it("isSmoothScrolling 反映平滑动画的生命周期：开始为真，到底收尾或用户打断后为假", () => {
    const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "smooth-flag" }));
    const { el, state } = mount(result.current, {
      scrollHeight: 2000,
      clientHeight: 500,
      scrollTop: 200,
    });
    scroll(el);
    expect(result.current.isSmoothScrolling()).toBe(false);

    const scrollToSpy = vi.fn();
    el.scrollTo = scrollToSpy as unknown as typeof el.scrollTo;
    act(() => {
      result.current.scrollToBottom({ smooth: true });
    });
    expect(scrollToSpy).toHaveBeenCalledWith({ top: 2000, behavior: "smooth" });
    expect(result.current.isSmoothScrolling()).toBe(true);

    // 动画中途向下的 scroll 事件只是推进，动画仍在进行。
    state.scrollTop = 900;
    scroll(el);
    expect(result.current.isSmoothScrolling()).toBe(true);

    // 到底收尾 -> 恢复为 false。
    state.scrollTop = 1500;
    scroll(el);
    expect(result.current.isSmoothScrolling()).toBe(false);

    // 再次启动，用户滚轮向上打断 -> 立刻恢复为 false。
    state.scrollTop = 800;
    act(() => {
      result.current.scrollToBottom({ smooth: true });
    });
    expect(result.current.isSmoothScrolling()).toBe(true);
    act(() => {
      el.dispatchEvent(new WheelEvent("wheel", { deltaY: -40 }));
    });
    expect(result.current.isSmoothScrolling()).toBe(false);
  });

  it("prefers-reduced-motion 开启时回退到瞬时贴底写入", () => {
    const origMatchMedia = window.matchMedia;
    window.matchMedia = vi
      .fn()
      .mockReturnValue({ matches: true }) as unknown as typeof window.matchMedia;
    try {
      const { result } = renderHook(() => useTranscriptScroll({ ownerKey: "smooth-reduced" }));
      const { el, state } = mount(result.current, {
        scrollHeight: 2000,
        clientHeight: 500,
        scrollTop: 200,
      });
      scroll(el);
      const scrollToSpy = vi.fn();
      el.scrollTo = scrollToSpy as unknown as typeof el.scrollTo;

      act(() => {
        result.current.scrollToBottom({ smooth: true });
      });

      expect(scrollToSpy).not.toHaveBeenCalled();
      expect(state.scrollTop).toBe(1500);
      expect(result.current.isFollowing()).toBe(true);
    } finally {
      window.matchMedia = origMatchMedia;
    }
  });
});
