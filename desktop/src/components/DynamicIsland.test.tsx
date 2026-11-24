/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DynamicIsland } from "./DynamicIsland";
import { RunningMarquee } from "./RunningMarquee";
import type { IslandModel, IslandRunning } from "../lib/island/model";

const NOW = 1_700_000_000_000;

const empty: IslandModel = { running: [], finished: [], finishedOverflow: 0 };

const runningOnly: IslandModel = {
  running: [
    { threadId: "r1", title: "重构登录模块" },
    { threadId: "r2", title: "修复打包脚本" },
  ],
  finished: [],
  finishedOverflow: 0,
};

const finishedOnly: IslandModel = {
  running: [],
  finished: [
    { threadId: "f1", title: "迁移数据库", outcome: "failed", completedAt: NOW - 60_000 },
    { threadId: "f2", title: "补测试", outcome: "completed", completedAt: NOW - 120_000 },
  ],
  finishedOverflow: 1,
};

const mixed: IslandModel = {
  running: [{ threadId: "r1", title: "重构登录模块" }],
  finished: [{ threadId: "f1", title: "迁移数据库", outcome: "completed", completedAt: NOW - 60_000 }],
  finishedOverflow: 0,
};

afterEach(cleanup);

// 本工作区没有 `@testing-library/jest-dom`，`toBeInTheDocument` 不存在（会直接
// 抛 TypeError）。断言只用 vitest 内置的 `toBeTruthy` / `toBeNull`，与
// `StatusBar.test.tsx:38-39` 同一口径。

describe("DynamicIsland", () => {
  it("renders nothing at all for an empty model", () => {
    const { container } = render(<DynamicIsland model={empty} now={NOW} onOpen={() => {}} />);
    expect(container.firstChild).toBeNull();
  });

  it("renders the running marquee when only running exists", () => {
    render(<DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText(/2 个运行中/)).toBeTruthy();
  });

  it("renders the finished list with an overflow hint", () => {
    render(<DynamicIsland model={finishedOnly} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText("迁移数据库")).toBeTruthy();
    expect(screen.getByText("补测试")).toBeTruthy();
    expect(screen.getByText(/还有 1 个/)).toBeTruthy();
  });

  it("renders both sections when finished and running coexist", () => {
    render(<DynamicIsland model={mixed} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText("迁移数据库")).toBeTruthy();
    expect(screen.getByText(/1 个运行中/)).toBeTruthy();
  });

  it("reports the clicked finished thread id", () => {
    const onOpen = vi.fn();
    render(<DynamicIsland model={finishedOnly} now={NOW} onOpen={onOpen} />);
    // 项目统一用 `fireEvent` 而不是 `user-event`（后者没有安装）。
    fireEvent.click(screen.getByText("迁移数据库"));
    expect(onOpen).toHaveBeenCalledWith("f1");
  });

  it("shows 刚才 for a just-finished item", () => {
    const justNow: IslandModel = {
      running: [],
      finished: [{ threadId: "f1", title: "刚跑完", outcome: "completed", completedAt: NOW - 1000 }],
      finishedOverflow: 0,
    };
    render(<DynamicIsland model={justNow} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText("刚刚")).toBeTruthy();
  });

  // 用户明确选的是「完成在上、运行中在下」（决策 #5）。顺序反了没有任何既有
  // 断言会失败，所以单独钉一次：光测「两段都渲染了」分不出谁在上面。
  it("puts finished above running", () => {
    render(<DynamicIsland model={mixed} now={NOW} onOpen={() => {}} />);
    const finished = screen.getByText("迁移数据库");
    const running = screen.getByText(/1 个运行中/);
    // DOCUMENT_POSITION_FOLLOWING = running 排在 finished 之后。
    expect(finished.compareDocumentPosition(running) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  // 「N 分钟前」的参数顺序：`relativeTime(completedAt, now)`。传反了不会立刻炸
  // （负差值按「刚刚」显示），只是永远停在「刚刚」，所以必须有一条断言钉住
  // 具体分钟数——`finishedOnly` 的 f1 正好是 60 秒前。
  it("shows elapsed minutes for an older item", () => {
    render(<DynamicIsland model={finishedOnly} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText("1 分钟前")).toBeTruthy();
    expect(screen.getByText("2 分钟前")).toBeTruthy();
  });

  // 三种结果必须视觉可分（图标不同），否则用户看不出哪个失败了。
  it("distinguishes failed from completed", () => {
    render(<DynamicIsland model={finishedOnly} now={NOW} onOpen={() => {}} />);
    const rows = screen.getAllByTestId("island-finished-row");
    expect(rows[0].textContent).toContain("✗");
    expect(rows[1].textContent).toContain("✓");
  });

  it("marks the finished list as the status region for assistive tech", () => {
    render(<DynamicIsland model={mixed} now={NOW} onOpen={() => {}} />);
    const region = screen.getByRole("status");
    // 播报区必须包含完成项（用户需要被告诉的就是这个）……
    expect(region.textContent).toContain("迁移数据库");
    // ……且不能包含走马灯：`role="status"` 隐含 `aria-atomic="true"`，走马灯
    // 每 4 秒转一次会把完成提示重读冲掉。
    expect(region.textContent).not.toContain("个运行中");
  });

  // 播报区必须**先于内容存在**：live region 只在「节点已在 DOM、之后内容变化」
  // 时才播报。若等第一条完成项到来时才插入 region，读屏软件普遍不播报，
  // 而「任务跑完了」正是本功能存在的唯一理由。
  it("mounts the live region before the first finished item arrives", () => {
    const { rerender } = render(
      <DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} />,
    );
    // 只有运行中时，region 已经在 DOM 里，且是空的（不能把胶囊撑高）。
    const region = screen.getByRole("status");
    expect(region.textContent).toBe("");

    rerender(
      <DynamicIsland
        model={{
          running: [],
          finished: [
            { threadId: "f1", title: "刚刚跑完", outcome: "completed", completedAt: NOW - 1000 },
          ],
          finishedOverflow: 0,
        }}
        now={NOW}
        onOpen={() => {}}
      />,
    );
    // 同一个节点，内容变了——这才是会被播报的形态。
    expect(screen.getByRole("status")).toBe(region);
    expect(region.textContent).toContain("刚刚跑完");
  });

  it("keeps the marquee out of the live region content", () => {
    // 走马灯可以存在，但它的文字不能进播报区，否则每 4 秒重读一次。
    render(<DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} />);
    expect(screen.getByRole("status").textContent ?? "").not.toContain("个运行中");
  });

  // 设计文档 §8.4：动效必须遵守「减少动态效果」。
  // 断言方式：任何以 `animate-` 开头的类名都是裸用（无 motion-safe 前缀），
  // 一律算违规。`motion-safe:animate-pulse` 不以 `animate-` 开头，能通过。
  it("does not animate unconditionally", () => {
    const { container } = render(<DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} />);
    const offenders: string[] = [];
    for (const node of container.querySelectorAll("*")) {
      for (const className of node.className.split(/\s+/)) {
        if (className.startsWith("animate-")) offenders.push(className);
      }
    }
    expect(offenders, "use motion-safe:animate-* instead of a bare animate-*").toEqual([]);
  });
});

/**
 * 走马灯是用户点名的核心交互（「像走马灯一样播放这几个任务」），行为必须有测试
 * 钉住，不能只测「渲染出了 2 个运行中」。四条：会自己往前走、悬停停下、点击
 * 打开的是当前显示的那条、单条不起定时器。
 *
 * 用 `vi.useFakeTimers` + `act(advanceTimersByTime)`，与 `ThreadSidebar.test.tsx:345`
 * 同一套做法（本仓库没有 user-event）。
 */
describe("RunningMarquee", () => {
  const two: IslandRunning[] = [
    { threadId: "r1", title: "重构登录模块" },
    { threadId: "r2", title: "修复打包脚本" },
  ];

  afterEach(() => {
    vi.useRealTimers();
  });

  it("rotates to the next title on its own", () => {
    vi.useFakeTimers();
    render(<RunningMarquee items={two} onOpen={() => {}} intervalMs={1000} />);
    // 排序保证：r1 在前（`buildIslandModel` 按 threadId 排），先看到 r1。
    expect(screen.getByText("重构登录模块")).toBeTruthy();
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(screen.getByText("修复打包脚本")).toBeTruthy();
    // 走完一圈回到第一条。
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(screen.getByText("重构登录模块")).toBeTruthy();
  });

  it("pauses while hovered and resumes after leaving", () => {
    vi.useFakeTimers();
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} intervalMs={1000} />);
    const root = container.firstElementChild as HTMLElement;
    fireEvent.mouseEnter(root);
    act(() => {
      vi.advanceTimersByTime(5000);
    });
    // 悬停期间一个字节都不许动，否则想点时正好换走（设计文档 §5）。
    expect(screen.getByText("重构登录模块")).toBeTruthy();
    fireEvent.mouseLeave(root);
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(screen.getByText("修复打包脚本")).toBeTruthy();
  });

  it("opens the thread currently displayed, not the first one", () => {
    vi.useFakeTimers();
    const onOpen = vi.fn();
    render(<RunningMarquee items={two} onOpen={onOpen} intervalMs={1000} />);
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    fireEvent.click(screen.getByText("修复打包脚本"));
    expect(onOpen).toHaveBeenCalledWith("r2");
  });

  it("does not start a timer for a single running thread", () => {
    vi.useFakeTimers();
    const onOpen = vi.fn();
    render(<RunningMarquee items={[two[0]]} onOpen={onOpen} intervalMs={1000} />);
    // 只断言「标题没变」证明不了没起定时器：`nextMarqueeIndex(0, 1)` 恒为 0，
    // 就算定时器空转，画面也一模一样（实测删掉守卫这条用例仍全绿）。直接数
    // 定时器个数才是真的钉住了「单条不轮播」。
    expect(vi.getTimerCount()).toBe(0);
    act(() => {
      vi.advanceTimersByTime(10_000);
    });
    expect(vi.getTimerCount()).toBe(0);
    expect(screen.getByText("重构登录模块")).toBeTruthy();
  });
});
