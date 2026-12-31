/** @vitest-environment jsdom */
import { useRef, type ReactElement } from "react";
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { setActiveLocale } from "../lib/i18n";
import type { TurnMilestone } from "../lib/turnMilestones";
import {
  MAX_RAIL_TICKS,
  MIN_RAIL_SLACK_PX,
  TurnMilestoneRail,
  type TurnMilestoneRailProps,
} from "./TurnMilestoneRail";

afterEach(() => {
  cleanup();
  vi.useRealTimers();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  setActiveLocale("zh-CN");
});

function makeMilestones(count: number): TurnMilestone[] {
  return Array.from({ length: count }, (_, i) => ({
    id: `user-t${i + 1}`,
    index: i * 3,
    ordinal: i + 1,
    preview: `问题 ${i + 1}`,
    turnId: `t${i + 1}`,
    startedAt: 1_700_000_000_000 + i * 60_000,
    durationMs: (i + 1) * 10_000,
    isLatest: i === count - 1,
  }));
}

/** jsdom 无布局：构造带 left / width 的 DOMRect。 */
function domRect(top: number, left: number, height: number, width = 0): DOMRect {
  return {
    top,
    left,
    bottom: top + height,
    right: left + width,
    width,
    height,
    x: left,
    y: top,
    toJSON: () => ({}),
  } as DOMRect;
}

const ROW_HEIGHT = 50;
const POPOVER_ITEM_HEIGHT = 28;
const POPOVER_VIEWPORT_HEIGHT = 120;

/**
 * 与 MainLayout 一致的挂载结构：scroller 与 `[data-transcript-content]` 先挂好，
 * rail 通过 ref 读取同一个 scroller，避免首帧 ref 为空造成的假象。
 */
interface RailHarnessProps {
  milestones: ReadonlyArray<TurnMilestone>;
  rows?: number;
  isMobile?: boolean;
  hasOlder?: boolean;
  leftSlackOverride?: number;
  onJump?: (milestone: TurnMilestone) => void;
}

function RailHarness({
  milestones,
  rows = 0,
  isMobile = false,
  hasOlder,
  leftSlackOverride,
  onJump,
}: RailHarnessProps): ReactElement {
  const scrollerRef = useRef<HTMLDivElement | null>(null);
  const props: TurnMilestoneRailProps = {
    milestones,
    scrollerRef,
    isMobile,
    hasOlder,
    onJump: onJump ?? (() => {}),
    leftSlackOverride,
  };
  return (
    <div className="relative">
      <div data-transcript-scroller="" ref={scrollerRef}>
        <div data-transcript-content="">
          {Array.from({ length: rows }, (_, i) => (
            <div key={i} data-item-index={i} />
          ))}
        </div>
      </div>
      <TurnMilestoneRail {...props} />
      <button type="button">外面</button>
    </div>
  );
}

/** 让 scroller 顶边为 0，第 `firstVisibleRow` 行的底边刚好越过 24px 视口上沿。 */
function installScrollerGeometry(scroller: HTMLElement, firstVisibleRow: number): void {
  scroller.getBoundingClientRect = () => domRect(0, 0, 600, 320);
  for (const row of Array.from(scroller.querySelectorAll<HTMLElement>("[data-item-index]"))) {
    const index = Number(row.getAttribute("data-item-index"));
    const top = (index - firstVisibleRow) * ROW_HEIGHT;
    row.getBoundingClientRect = () => domRect(top, 0, ROW_HEIGHT, 320);
  }
}

/** 给浮层列表里的每条 `[data-turn-milestone-item]` 装上可计算的纵向度量。 */
function stubPopoverListGeometry(): void {
  vi.spyOn(HTMLElement.prototype, "offsetTop", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    if (!this.hasAttribute("data-turn-milestone-item") || this.parentElement === null) return 0;
    const siblings = Array.from(this.parentElement.querySelectorAll("[data-turn-milestone-item]"));
    return siblings.indexOf(this) * POPOVER_ITEM_HEIGHT;
  });
  vi.spyOn(HTMLElement.prototype, "offsetHeight", "get").mockImplementation(function (
    this: HTMLElement,
  ) {
    return this.hasAttribute("data-turn-milestone-item") ? POPOVER_ITEM_HEIGHT : 0;
  });
  vi.spyOn(Element.prototype, "clientHeight", "get").mockImplementation(function (this: Element) {
    return this.hasAttribute("data-turn-milestone-list") ? POPOVER_VIEWPORT_HEIGHT : 0;
  });
}

/** 手工推进 rAF：断言节流（多次 scroll 只排一帧）与回调效果。 */
function mockAnimationFrames() {
  const queue: FrameRequestCallback[] = [];
  const raf = vi
    .spyOn(window, "requestAnimationFrame")
    .mockImplementation((cb: FrameRequestCallback) => {
      queue.push(cb);
      return queue.length;
    });
  vi.spyOn(window, "cancelAnimationFrame").mockImplementation(() => {});
  const flush = () => {
    const pending = queue.splice(0, queue.length);
    for (const cb of pending) {
      act(() => {
        cb(0);
      });
    }
  };
  return { raf, queue, flush };
}

function activeTickIds(container: HTMLElement): string[] {
  return Array.from(container.querySelectorAll<HTMLElement>("[data-turn-milestone-tick]"))
    .filter((el) => el.getAttribute("aria-current") === "location")
    .map((el) => el.getAttribute("data-turn-milestone-tick") ?? "");
}

/** 构造一个独立于 React 渲染树的 transcript scroller 节点（用于模拟 ref 晚挂载）。 */
function buildScrollerDom(rows: number): HTMLDivElement {
  const scroller = document.createElement("div");
  scroller.setAttribute("data-transcript-scroller", "");
  const content = document.createElement("div");
  content.setAttribute("data-transcript-content", "");
  for (let i = 0; i < rows; i += 1) {
    const row = document.createElement("div");
    row.setAttribute("data-item-index", String(i));
    content.appendChild(row);
  }
  scroller.appendChild(content);
  return scroller;
}

/** 为 `[data-turn-milestone-ticks]` 挂载固定步长几何，方便测指针 Y 坐标就近吸附。 */
function stubTicksRect(container: HTMLElement, top = 100, tickCount = 5): HTMLElement {
  const ticks = container.querySelector<HTMLElement>("[data-turn-milestone-ticks]")!;
  ticks.getBoundingClientRect = () => domRect(top, 20, tickCount * 16, 24);
  return ticks;
}

describe("TurnMilestoneRail", () => {
  it("renders nothing when mobile, empty milestones, or left slack is below threshold", () => {
    const scrollerRef = { current: null };
    const onJump = vi.fn();

    const { container: c1 } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(3)}
        scrollerRef={scrollerRef}
        isMobile={true}
        onJump={onJump}
        leftSlackOverride={120}
      />,
    );
    expect(c1.querySelector("[data-turn-milestone-rail]")).toBeNull();

    const { container: c2 } = render(
      <TurnMilestoneRail
        milestones={[]}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={120}
      />,
    );
    expect(c2.querySelector("[data-turn-milestone-rail]")).toBeNull();

    const { container: c3 } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(3)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={MIN_RAIL_SLACK_PX - 1}
      />,
    );
    expect(c3.querySelector("[data-turn-milestone-rail]")).toBeNull();

    // 阈值边界本身应渲染
    const { container: c4 } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(3)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={MIN_RAIL_SLACK_PX}
      />,
    );
    expect(c4.querySelector("[data-turn-milestone-rail]")).toBeTruthy();
  });

  it("renders collapsed ticks by default and expands popover on hover, then closes after leave delay", () => {
    vi.useFakeTimers();
    const scrollerRef = { current: null };
    const onJump = vi.fn();
    const { container } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(3)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={100}
      />,
    );

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    expect(rail).toBeTruthy();
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
    expect(container.querySelectorAll("[data-turn-milestone-tick]").length).toBe(3);

    fireEvent.mouseEnter(rail);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();
    expect(screen.getByText("对话时间线 · 共 3 轮")).toBeTruthy();
    expect(screen.getByText("问题 1")).toBeTruthy();
    expect(screen.getByText("问题 3")).toBeTruthy();

    fireEvent.mouseLeave(rail);
    // 140ms 离开缓冲内仍保持展开
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();
    act(() => {
      vi.advanceTimersByTime(139);
    });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });

  it("keeps the popover open when the pointer re-enters within the leave delay", () => {
    vi.useFakeTimers();
    const scrollerRef = { current: null };
    const { container } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(3)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={vi.fn()}
        leftSlackOverride={100}
      />,
    );

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);
    fireEvent.mouseLeave(rail);
    act(() => {
      vi.advanceTimersByTime(100);
    });
    fireEvent.mouseEnter(rail);
    act(() => {
      vi.advanceTimersByTime(200);
    });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();
  });

  it("jumps to selected milestone, closes popover immediately, and omits the header jump-latest button", () => {
    const scrollerRef = { current: null };
    const onJump = vi.fn();
    const milestones = makeMilestones(4);
    const { container } = render(
      <TurnMilestoneRail
        milestones={milestones}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={onJump}
        leftSlackOverride={100}
      />,
    );

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);

    // 浮窗右上角不再渲染「最新」跳转按钮；列表最后一项行内的「最新」徽标保持存在。
    expect(screen.queryByRole("button", { name: "跳转到上一次交互" })).toBeNull();
    expect(
      container.querySelector<HTMLElement>('[data-turn-milestone-item="user-t4"]')!.textContent,
    ).toContain("最新");

    fireEvent.click(screen.getByText("问题 2"));
    expect(onJump).toHaveBeenCalledWith(milestones[1]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });

  it("shows older-history hint when hasOlder is true and caps collapsed ticks at MAX_RAIL_TICKS", () => {
    const milestones = makeMilestones(60);
    const { container, rerender } = render(
      <RailHarness milestones={milestones} hasOlder={false} leftSlackOverride={100} />,
    );

    expect(container.querySelectorAll("[data-turn-milestone-tick]").length).toBeLessThanOrEqual(
      MAX_RAIL_TICKS,
    );
    // 抽样始终保留第一条与最后一条
    expect(container.querySelector('[data-turn-milestone-tick="user-t1"]')).toBeTruthy();
    expect(container.querySelector('[data-turn-milestone-tick="user-t60"]')).toBeTruthy();

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);
    expect(screen.queryByText("更早对话需向上滚动加载")).toBeNull();
    expect(container.querySelectorAll("[data-turn-milestone-item]").length).toBe(60);

    rerender(<RailHarness milestones={milestones} hasOlder={true} leftSlackOverride={100} />);
    expect(screen.getByText("更早对话需向上滚动加载")).toBeTruthy();
    expect(container.querySelectorAll("[data-turn-milestone-item]").length).toBe(60);
  });

  it("closes popover on Escape key", () => {
    const scrollerRef = { current: null };
    const { container } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(2)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={vi.fn()}
        leftSlackOverride={100}
      />,
    );

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();

    fireEvent.keyDown(rail, { key: "Escape" });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });

  it("opens the popover on keyboard focus and closes only when focus leaves the rail", () => {
    const { container } = render(
      <RailHarness milestones={makeMilestones(3)} leftSlackOverride={100} />,
    );
    const tick1 = container.querySelector<HTMLButtonElement>('[data-turn-milestone-tick="user-t1"]')!;
    const tick2 = container.querySelector<HTMLButtonElement>('[data-turn-milestone-tick="user-t2"]')!;
    const outside = screen.getByRole("button", { name: "外面" });

    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
    act(() => {
      tick1.focus();
    });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();

    // 焦点在轨道内部移动不关闭浮层
    act(() => {
      tick2.focus();
    });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();

    // 焦点离开 nav 容器才关闭
    act(() => {
      outside.focus();
    });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });

  it("renders a single milestone and marks it as the latest one", () => {
    const { container } = render(
      <RailHarness milestones={makeMilestones(1)} leftSlackOverride={100} />,
    );
    expect(container.querySelectorAll("[data-turn-milestone-tick]").length).toBe(1);

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);
    expect(screen.getByText("对话时间线 · 共 1 轮")).toBeTruthy();
    expect(container.querySelectorAll("[data-turn-milestone-item]").length).toBe(1);
    const item = container.querySelector<HTMLElement>('[data-turn-milestone-item="user-t1"]')!;
    expect(item.textContent).toContain("最新");
  });

  it("positions the rail inside the left slack and keeps the outer container click-through", () => {
    const scrollerRef = { current: null };
    const props = {
      milestones: makeMilestones(2),
      scrollerRef,
      isMobile: false,
      onJump: vi.fn(),
    };
    const { container, rerender } = render(
      <TurnMilestoneRail {...props} leftSlackOverride={100} />,
    );

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    const outer = rail.parentElement as HTMLElement;
    expect(outer.className.split(" ")).toEqual(
      expect.arrayContaining([
        "pointer-events-none",
        "absolute",
        "inset-y-3",
        "left-0",
        "z-[15]",
        "flex",
        "items-center",
      ]),
    );
    expect(rail.className.split(" ")).toEqual(
      expect.arrayContaining(["pointer-events-auto", "max-h-[65%]"]),
    );
    // leftSlack 100 → min(floor((100 - 36) / 2), 64) = 32
    expect(outer.style.paddingLeft).toBe("32px");

    rerender(<TurnMilestoneRail {...props} leftSlackOverride={MIN_RAIL_SLACK_PX} />);
    expect(
      (container.querySelector("[data-turn-milestone-rail]")!.parentElement as HTMLElement).style
        .paddingLeft,
    ).toBe("6px");

    rerender(<TurnMilestoneRail {...props} leftSlackOverride={300} />);
    expect(
      (container.querySelector("[data-turn-milestone-rail]")!.parentElement as HTMLElement).style
        .paddingLeft,
    ).toBe("132px");
  });

  it("keeps the rail inside the left slack at the minimum threshold so it never intrudes into content", () => {
    const scrollerRef = { current: null };
    const { container } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(2)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={vi.fn()}
        leftSlackOverride={MIN_RAIL_SLACK_PX}
      />,
    );
    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    const outer = rail.parentElement as HTMLElement;
    const railLeft = Number.parseFloat(outer.style.paddingLeft);
    expect(railLeft).toBeGreaterThanOrEqual(0);
    // 轨道本体约 36px 宽，left + 36 不得越过 leftSlack 进入正文列。
    expect(railLeft + 36).toBeLessThanOrEqual(MIN_RAIL_SLACK_PX);
  });

  it("measures the left slack from the transcript content via ResizeObserver and window resize", () => {
    const observed: Element[] = [];
    let disconnected = 0;
    class FakeResizeObserver {
      observe(target: Element) {
        observed.push(target);
      }
      unobserve() {}
      disconnect() {
        disconnected += 1;
      }
    }
    vi.stubGlobal("ResizeObserver", FakeResizeObserver);

    let contentLeft = 140;
    vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockImplementation(function (
      this: HTMLElement,
    ) {
      if (this.hasAttribute("data-transcript-content")) return domRect(0, contentLeft, 400);
      if (this.hasAttribute("data-transcript-scroller")) return domRect(0, 20, 600);
      return domRect(0, 0, 0);
    });

    const { container, unmount } = render(<RailHarness milestones={makeMilestones(2)} />);
    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]");
    expect(rail).toBeTruthy();
    // 140 - 20 = 120 → min(floor((120 - 36) / 2), 84) = 42
    expect((rail!.parentElement as HTMLElement).style.paddingLeft).toBe("42px");
    expect(observed).toContain(container.querySelector("[data-transcript-scroller]"));
    expect(observed).toContain(container.querySelector("[data-transcript-content]"));

    // 窗口变窄：左侧空白 60 - 20 = 40 < 48 → 时间线隐藏
    contentLeft = 60;
    act(() => {
      window.dispatchEvent(new Event("resize"));
    });
    expect(container.querySelector("[data-turn-milestone-rail]")).toBeNull();

    unmount();
    expect(disconnected).toBe(1);
  });

  it("falls back to the attachment label and never fabricates timestamps", () => {
    const base = makeMilestones(4);
    const startedAt = new Date(2026, 0, 2, 9, 5).getTime();
    const milestones: TurnMilestone[] = [
      { ...base[0], preview: "", durationMs: null, startedAt: null },
      { ...base[1], preview: "有耗时", durationMs: 12_000, startedAt: 1_700_000_000_000 },
      { ...base[2], preview: "只有开始时间", durationMs: null, startedAt },
      { ...base[3], preview: "无时间", durationMs: null, startedAt: null, isLatest: true },
    ];
    const { container } = render(
      <RailHarness milestones={milestones} leftSlackOverride={100} />,
    );

    // 收起态刻度用 itemAria，空预览回退附件文案
    expect(screen.getByRole("button", { name: "跳转到第 1 轮：[附件消息]" })).toBeTruthy();

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);
    const item = (ordinal: number) =>
      container.querySelector<HTMLElement>(`[data-turn-milestone-item="user-t${ordinal}"]`)!;

    expect(item(1).textContent).toBe("#1[附件消息]");
    expect(item(2).textContent).toContain("12 秒");
    expect(item(3).textContent).toContain("09:05");
    expect(item(4).textContent).toBe("#4无时间最新");
  });

  it("tracks the active milestone from the first visible row, throttled by rAF", () => {
    const frames = mockAnimationFrames();
    const { container } = render(
      <RailHarness milestones={makeMilestones(10)} rows={30} leftSlackOverride={100} />,
    );
    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;

    // 尚无可见行（jsdom 无布局）→ 回退第一条
    expect(activeTickIds(container)).toEqual(["user-t1"]);

    installScrollerGeometry(scroller, 12);
    fireEvent.scroll(scroller);
    fireEvent.scroll(scroller);
    fireEvent.scroll(scroller);
    expect(frames.raf).toHaveBeenCalledTimes(1);
    // 帧还没跑，活跃轮次还没更新
    expect(activeTickIds(container)).toEqual(["user-t1"]);

    frames.flush();
    // 第一个可见行 data-item-index=12 → index <= 12 的最后一条是第 5 轮（index 12）
    expect(activeTickIds(container)).toEqual(["user-t5"]);
  });

  it("falls back to the first milestone when no row is visible (spec §3.4)", () => {
    const frames = mockAnimationFrames();
    const { container } = render(
      <RailHarness milestones={makeMilestones(10)} rows={30} leftSlackOverride={100} />,
    );
    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;

    installScrollerGeometry(scroller, 12);
    fireEvent.scroll(scroller);
    frames.flush();
    expect(activeTickIds(container)).toEqual(["user-t5"]);

    // 所有行都滚到视口上方：找不到可见行 → 回退第一条（而不是最后一条）
    installScrollerGeometry(scroller, 100);
    fireEvent.scroll(scroller);
    frames.flush();
    expect(activeTickIds(container)).toEqual(["user-t1"]);
    expect(
      container.querySelector('[data-turn-milestone-tick="user-t10"]')!.getAttribute("aria-current"),
    ).toBeNull();
  });

  it("re-evaluates the active milestone when the milestone list changes", () => {
    const frames = mockAnimationFrames();
    const { container, rerender } = render(
      <RailHarness milestones={makeMilestones(10)} rows={30} leftSlackOverride={100} />,
    );
    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
    installScrollerGeometry(scroller, 12);
    fireEvent.scroll(scroller);
    frames.flush();
    expect(activeTickIds(container)).toEqual(["user-t5"]);

    // 只剩前 4 轮（index 0/3/6/9）→ index <= 12 的最后一条变成第 4 轮
    rerender(<RailHarness milestones={makeMilestones(4)} rows={30} leftSlackOverride={100} />);
    expect(activeTickIds(container)).toEqual(["user-t4"]);
  });

  it("scrolls the popover list to the active item without touching the transcript scroller", () => {
    const frames = mockAnimationFrames();
    const { container } = render(
      <RailHarness milestones={makeMilestones(10)} rows={30} leftSlackOverride={100} />,
    );
    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
    const scrollerWrites: number[] = [];
    let scrollerScrollTop = 0;
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => scrollerScrollTop,
      set: (value: number) => {
        scrollerWrites.push(value);
        scrollerScrollTop = value;
      },
    });
    installScrollerGeometry(scroller, 12);
    fireEvent.scroll(scroller);
    frames.flush();
    expect(activeTickIds(container)).toEqual(["user-t5"]);

    stubPopoverListGeometry();
    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);

    const popover = container.querySelector<HTMLElement>("[data-turn-milestone-popover]")!;
    expect(popover.className).toContain("max-h-[360px]");
    const list = container.querySelector<HTMLElement>("[data-turn-milestone-list]")!;
    expect(list.className).toContain("overflow-y-auto");
    expect(list.className).toContain("[scrollbar-width:none]");
    expect(
      container.querySelector('[data-turn-milestone-item="user-t5"]')!.getAttribute("aria-current"),
    ).toBe("location");

    // 第 5 项 offsetTop = 4 * 28 = 112、底边 140 > 视口 120 → 列表自身滚到可见位置
    expect(list.scrollTop).toBeGreaterThan(0);
    expect(list.scrollTop).toBeLessThanOrEqual(112);
    expect(list.scrollTop + POPOVER_VIEWPORT_HEIGHT).toBeGreaterThanOrEqual(140);
    // 不是滚到最新一项（#10 需要 scrollTop = 160）
    expect(list.scrollTop).toBeLessThan(160);
    // 绝不写 transcript scroller 的 scrollTop
    expect(scrollerWrites).toEqual([]);
  });

  it("closes the popover when milestones switch to another conversation", () => {
    const milestones = makeMilestones(3);
    const { container, rerender } = render(
      <RailHarness milestones={milestones} leftSlackOverride={100} />,
    );
    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    fireEvent.mouseEnter(rail);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();

    rerender(
      <RailHarness
        milestones={makeMilestones(3).map((m, i) => ({ ...m, id: `other-${i + 1}` }))}
        leftSlackOverride={100}
      />,
    );
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });

  it("jumps directly when a collapsed tick is clicked", () => {
    const milestones = makeMilestones(4);
    const onJump = vi.fn();
    const { container } = render(
      <RailHarness milestones={milestones} onJump={onJump} leftSlackOverride={100} />,
    );
    fireEvent.click(container.querySelector<HTMLElement>('[data-turn-milestone-tick="user-t2"]')!);
    expect(onJump).toHaveBeenCalledWith(milestones[1]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });

  it("measures the slack and attaches tracking when scrollerRef.current attaches after mount", () => {
    const frames = mockAnimationFrames();
    const observed: Element[] = [];
    class FakeResizeObserver {
      observe(target: Element) {
        observed.push(target);
      }
      unobserve() {}
      disconnect() {}
    }
    vi.stubGlobal("ResizeObserver", FakeResizeObserver);

    const scrollerRef: { current: HTMLDivElement | null } = { current: null };
    const { container, unmount } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(10)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={vi.fn()}
      />,
    );
    // 首帧 ref 为空：未测量到空白 → 轨道不渲染；有界 rAF 重试已排上
    expect(container.querySelector("[data-turn-milestone-rail]")).toBeNull();
    expect(frames.queue.length).toBeGreaterThan(0);

    // DOM 节点晚挂载（不触发 rail 重渲染，只写 ref.current）
    const scroller = buildScrollerDom(30);
    document.body.appendChild(scroller);
    scroller.querySelector<HTMLElement>("[data-transcript-content]")!.getBoundingClientRect = () =>
      domRect(0, 140, 400, 320);
    installScrollerGeometry(scroller, 12);
    // alias geometry 默认 scroller left=0；这里改成 20，使 slack = 140 - 20 = 120
    scroller.getBoundingClientRect = () => domRect(0, 20, 600, 320);
    scrollerRef.current = scroller;

    frames.flush();
    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]");
    expect(rail).toBeTruthy();
    // 140 - 20 = 120 → min(floor((120 - 36) / 2), 84) = 42
    expect((rail!.parentElement as HTMLElement).style.paddingLeft).toBe("42px");
    expect(observed).toContain(scroller);
    expect(observed).toContain(scroller.querySelector("[data-transcript-content]"));

    // 滚动追踪监听也已挂上：几何变化 + scroll 后 rAF flush 更新活跃轮次
    expect(activeTickIds(container)).toEqual(["user-t5"]);
    installScrollerGeometry(scroller, 27);
    fireEvent.scroll(scroller);
    frames.flush();
    expect(activeTickIds(container)).toEqual(["user-t10"]);

    scroller.remove();
    unmount();
  });

  it("stops retrying when scrollerRef.current never attaches", () => {
    const frames = mockAnimationFrames();
    const scrollerRef: { current: HTMLDivElement | null } = { current: null };
    const { container, unmount } = render(
      <TurnMilestoneRail
        milestones={makeMilestones(3)}
        scrollerRef={scrollerRef}
        isMobile={false}
        onJump={vi.fn()}
        leftSlackOverride={100}
      />,
    );

    for (let i = 0; i < 80; i += 1) frames.flush();
    // 有界重试：耗尽后不再排新帧，不会无限 rAF 循环
    expect(frames.queue.length).toBe(0);
    expect(container.querySelector("[data-turn-milestone-rail]")).toBeTruthy();
    expect(activeTickIds(container)).toEqual([]);

    unmount();
  });

  it("uses the English i18n strings and duration format when locale is en", () => {
    setActiveLocale("en");
    const milestones = makeMilestones(2);
    const { container } = render(
      <RailHarness milestones={milestones} hasOlder={true} leftSlackOverride={100} />,
    );
    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    expect(rail.getAttribute("aria-label")).toBe("Conversation turn timeline");
    fireEvent.mouseEnter(rail);
    expect(screen.getByText("Timeline · 2 turns")).toBeTruthy();
    expect(screen.getByText("Scroll up to load earlier turns")).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Jump to latest interaction" })).toBeNull();
    expect(container.querySelector('[data-turn-milestone-item="user-t1"]')!.textContent).toContain(
      "10s",
    );
    expect(container.querySelector('[data-turn-milestone-item="user-t2"]')!.textContent).toContain(
      "Latest",
    );
  });

  it("selects the nearest tick by pointer distance and creates a smooth wave across neighbors", () => {
    const { container } = render(
      <RailHarness milestones={makeMilestones(5)} leftSlackOverride={100} />,
    );
    stubTicksRect(container, 100, 5);
    const track = container.querySelector<HTMLElement>("[data-turn-milestone-track]")!;

    // 步长 16px：第 2 根中心在 100 + 2.5*16 = 140；放在 134（偏向第 2 根，但仍位于第 1 与第 2 根之间）
    fireEvent.mouseMove(track, { clientY: 134 });

    const ticks = Array.from(container.querySelectorAll<HTMLElement>("[data-turn-milestone-tick]"));
    expect(ticks[2].getAttribute("data-turn-milestone-nearest")).toBe("true");
    expect(ticks[1].getAttribute("data-turn-milestone-nearest")).toBeNull();

    const widths = ticks.map((btn) => Number.parseFloat(btn.querySelector("span")!.style.width));
    // 第 2 根最长，紧邻的第 1 根大于远端的第 4 根
    expect(widths[2]).toBe(22);
    expect(widths[1]).toBeGreaterThan(widths[4]);

    // 鼠标移到 128（精确中点 100 + 2*16 = 132 偏上 → 128 离第 1 根中心 124 更近）
    fireEvent.mouseMove(track, { clientY: 128 });
    expect(ticks[1].getAttribute("data-turn-milestone-nearest")).toBe("true");
    expect(ticks[2].getAttribute("data-turn-milestone-nearest")).toBeNull();

    // 离开轨道后清除就近选中态并恢复默认宽度
    fireEvent.mouseLeave(track);
    expect(container.querySelector("[data-turn-milestone-nearest]")).toBeNull();
  });

  it("jumps to the nearest milestone when clicking between ticks or on the track vertical padding", () => {
    const milestones = makeMilestones(4);
    const onJump = vi.fn();
    const { container } = render(
      <RailHarness milestones={milestones} onJump={onJump} leftSlackOverride={100} />,
    );
    stubTicksRect(container, 100, 4);
    const track = container.querySelector<HTMLElement>("[data-turn-milestone-track]")!;

    // 点击轨道上边距（top 之上 4px）→ 归属第 1 轮
    fireEvent.click(track, { clientY: 96 });
    expect(onJump).toHaveBeenLastCalledWith(milestones[0]);

    // 点击第 2 根与第 3 根之间偏下（中心 124 与 140，中点 132，取 135 → 第 3 轮 index=2）
    fireEvent.click(track, { clientY: 135 });
    expect(onJump).toHaveBeenLastCalledWith(milestones[2]);

    // 点击轨道下边距（bottom 之下 6px）→ 归属最后一轮
    fireEvent.click(track, { clientY: 170 });
    expect(onJump).toHaveBeenLastCalledWith(milestones[3]);
  });

  it("disables neighbor wave amplification when prefers-reduced-motion is active", () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query === "(prefers-reduced-motion: reduce)",
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));

    const { container } = render(
      <RailHarness milestones={makeMilestones(5)} leftSlackOverride={100} />,
    );
    stubTicksRect(container, 100, 5);
    const track = container.querySelector<HTMLElement>("[data-turn-milestone-track]")!;

    fireEvent.mouseMove(track, { clientY: 140 }); // 第 2 根中心
    const ticks = Array.from(container.querySelectorAll<HTMLElement>("[data-turn-milestone-tick]"));
    const widths = ticks.map((btn) => Number.parseFloat(btn.querySelector("span")!.style.width));
    expect(widths[2]).toBe(22);
    // 邻居第 1 根不放大，保持基础宽度 10px
    expect(widths[1]).toBe(10);
  });

  it("syncs the nearest rail tick to the popover highlight and scrolls the popover list without touching the transcript scroller", () => {
    const { container } = render(
      <RailHarness milestones={makeMilestones(10)} rows={30} leftSlackOverride={100} />,
    );
    const scroller = container.querySelector<HTMLElement>("[data-transcript-scroller]")!;
    const scrollerWrites: number[] = [];
    Object.defineProperty(scroller, "scrollTop", {
      configurable: true,
      get: () => 0,
      set: (value: number) => {
        scrollerWrites.push(value);
      },
    });

    stubTicksRect(container, 100, 10);
    stubPopoverListGeometry();

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    const track = container.querySelector<HTMLElement>("[data-turn-milestone-track]")!;

    fireEvent.mouseEnter(rail);
    // 移到第 8 根刻度中心：100 + 7.5 * 16 = 220 → user-t8
    fireEvent.mouseMove(track, { clientY: 220 });

    const previewedItem = container.querySelector<HTMLElement>(
      '[data-turn-milestone-item="user-t8"]',
    )!;
    expect(previewedItem.getAttribute("data-turn-milestone-previewed")).toBe("true");
    // 第 8 项 offsetTop = 7 * 28 = 196、底边 224，视口高度 120 → list.scrollTop >= 104
    const list = container.querySelector<HTMLElement>("[data-turn-milestone-list]")!;
    expect(list.scrollTop).toBeGreaterThanOrEqual(104);
    expect(list.scrollTop).toBeLessThanOrEqual(196);
    expect(scrollerWrites).toEqual([]);

    // 鼠标移入右侧浮层后，交还控制权给浮层自身悬停，清除左侧预选态
    const popover = container.querySelector<HTMLElement>("[data-turn-milestone-popover]")!;
    fireEvent.mouseEnter(popover);
    expect(container.querySelector("[data-turn-milestone-previewed]")).toBeNull();
    expect(container.querySelector("[data-turn-milestone-nearest]")).toBeNull();
    // 交还控制权时不要把列表拉回 active/latest（否则刚预选的项会被滚出视野）
    expect(list.scrollTop).toBeGreaterThanOrEqual(104);
  });

  it("syncs keyboard-focused tick to nearest state and popover previewed item", () => {
    const { container } = render(
      <RailHarness milestones={makeMilestones(4)} leftSlackOverride={100} />,
    );
    const tick3 = container.querySelector<HTMLButtonElement>('[data-turn-milestone-tick="user-t3"]')!;
    const outside = screen.getByRole("button", { name: "外面" });

    act(() => {
      tick3.focus();
    });
    expect(tick3.getAttribute("data-turn-milestone-nearest")).toBe("true");
    expect(
      container
        .querySelector<HTMLElement>('[data-turn-milestone-item="user-t3"]')!
        .getAttribute("data-turn-milestone-previewed"),
    ).toBe("true");

    act(() => {
      outside.focus();
    });
    expect(container.querySelector("[data-turn-milestone-nearest]")).toBeNull();
  });

  it("renders the magnetic track without any hover background fill while keeping hit padding", () => {
    const { container } = render(
      <RailHarness milestones={makeMilestones(4)} leftSlackOverride={100} />,
    );
    const track = container.querySelector<HTMLElement>("[data-turn-milestone-track]")!;
    const classes = track.className.split(/\s+/).filter(Boolean);

    expect(classes).toContain("cursor-pointer");
    expect(classes).toContain("px-1.5");
    expect(classes).toContain("py-2");
    expect(classes).not.toContain("transition-colors");
    expect(classes.some((cls) => cls.startsWith("hover:bg-") || cls.startsWith("bg-"))).toBe(
      false,
    );
  });

  it("keeps popover and pointer tracking active across consecutive track/tick clicks without leaving the rail", () => {
    const onJump = vi.fn();
    const milestones = makeMilestones(5);
    const { container } = render(
      <RailHarness milestones={milestones} onJump={onJump} leftSlackOverride={100} />,
    );
    stubTicksRect(container, 100, 5);

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    const track = container.querySelector<HTMLElement>("[data-turn-milestone-track]")!;
    const tick2 = container.querySelector<HTMLButtonElement>('[data-turn-milestone-tick="user-t2"]')!;
    const tick4 = container.querySelector<HTMLButtonElement>('[data-turn-milestone-tick="user-t4"]')!;

    fireEvent.mouseEnter(rail);
    fireEvent.mouseMove(track, { clientY: 124 });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();

    // 第一次点击刻度：触发跳转，但不关闭浮层、不清除指针态
    fireEvent.click(tick2);
    expect(onJump).toHaveBeenNthCalledWith(1, milestones[1]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();
    expect(container.querySelector('[data-turn-milestone-nearest="true"]')).toBeTruthy();

    // 不离开磁力条，继续移动并第二次点击另一刻度与轨道间隙，均应立即生效
    fireEvent.mouseMove(track, { clientY: 156 });
    fireEvent.click(tick4);
    expect(onJump).toHaveBeenNthCalledWith(2, milestones[3]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();

    fireEvent.click(track, { clientY: 108 });
    expect(onJump).toHaveBeenNthCalledWith(3, milestones[0]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();
  });

  it("re-opens the popover on track mousemove after a popover item click without requiring mouseleave first", () => {
    const onJump = vi.fn();
    const milestones = makeMilestones(4);
    const { container } = render(
      <RailHarness milestones={milestones} onJump={onJump} leftSlackOverride={100} />,
    );
    stubTicksRect(container, 100, 4);

    const rail = container.querySelector<HTMLElement>("[data-turn-milestone-rail]")!;
    const track = container.querySelector<HTMLElement>("[data-turn-milestone-track]")!;

    fireEvent.mouseEnter(rail);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();

    // 从浮层内点击条目：浮层仍立即收起
    fireEvent.click(screen.getByText("问题 2"));
    expect(onJump).toHaveBeenNthCalledWith(1, milestones[1]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();

    // 不触发 mouseLeave，直接在轨道上移动鼠标：浮层应立刻重新展开并可再次点击
    fireEvent.mouseMove(track, { clientY: 140 });
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeTruthy();

    fireEvent.click(screen.getByText("问题 3"));
    expect(onJump).toHaveBeenNthCalledWith(2, milestones[2]);
    expect(container.querySelector("[data-turn-milestone-popover]")).toBeNull();
  });
});
