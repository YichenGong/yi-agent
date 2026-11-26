/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DynamicIsland } from "./DynamicIsland";
import { RunningMarquee } from "./RunningMarquee";
import type { IslandModel, IslandRunning } from "../lib/island/model";

const NOW = 1_700_000_000_000;

const empty: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

const runningOnly: IslandModel = {
  awaiting: [],
  running: [
    { threadId: "r1", title: "重构登录模块" },
    { threadId: "r2", title: "修复打包脚本" },
  ],
  finished: [],
  finishedOverflow: 0,
};

const finishedOnly: IslandModel = {
  awaiting: [],
  running: [],
  finished: [
    { threadId: "f1", title: "迁移数据库", outcome: "failed", completedAt: NOW - 60_000 },
    { threadId: "f2", title: "补测试", outcome: "completed", completedAt: NOW - 120_000 },
  ],
  finishedOverflow: 1,
};

const mixed: IslandModel = {
  awaiting: [],
  running: [{ threadId: "r1", title: "重构登录模块" }],
  finished: [{ threadId: "f1", title: "迁移数据库", outcome: "completed", completedAt: NOW - 60_000 }],
  finishedOverflow: 0,
};

/** 只有一条等审批：岛必须显示，且是「待确认」类条目。 */
const awaitingOnly: IslandModel = {
  awaiting: [{ threadId: "p1", title: "重构登录模块", awaitingSince: NOW - 120_000 }],
  running: [],
  finished: [],
  finishedOverflow: 0,
};

/** 等审批与已完成并存：用来钉顺序与共用播报区。 */
const awaitingAndFinished: IslandModel = {
  awaiting: [{ threadId: "p1", title: "重构登录模块", awaitingSince: NOW - 120_000 }],
  running: [],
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
      awaiting: [],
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

  // 等审批是第三类条目（spec §4.2）：任务停住等用户决定，必须可见。
  // 图标与已完成同色（`text-fg-muted`），靠形状区分——不做颜色强调。
  it("renders an awaiting row with the pause icon and its label", () => {
    render(<DynamicIsland model={awaitingOnly} now={NOW} onOpen={() => {}} />);
    expect(screen.getByText("重构登录模块")).toBeTruthy();
    expect(screen.getByText("待审批")).toBeTruthy();
    expect(screen.getByText("⏸")).toBeTruthy();
  });

  // spec §6.3：「待审批」是可见文本，读屏要能读到。这条必须按**可访问名**断言：
  // `getByText` 默认不排除 `aria-hidden` 子树，用它测会在文本被隐藏时照样变绿，
  // 于是读屏用户听到的只有标题，分不出「卡在等审批」还是「已完成」。
  it("exposes the awaiting label to assistive tech", () => {
    render(<DynamicIsland model={awaitingOnly} now={NOW} onOpen={() => {}} />);
    expect(screen.getByRole("button", { name: /待审批/ })).toBeTruthy();
  });

  // 与上一条互为对照：已完成的相对时间每分钟变一次，放进可访问名会让读屏
  // 反复重播整表，所以必须继续对辅助技术隐藏。改 `IslandRow` 时容易把两者
  // 一起放开，这条钉住「只放开固定标签」。
  it("keeps the finished relative time hidden from assistive tech", () => {
    render(<DynamicIsland model={finishedOnly} now={NOW} onOpen={() => {}} />);
    // 视觉上仍在（1 分钟前是 f1 的水位）。
    expect(screen.getByText("1 分钟前")).toBeTruthy();
    // 但不得进入可访问名。
    expect(screen.queryByRole("button", { name: /分钟前/ })).toBeNull();
  });

  // 决策 2：等审批整体排在已完成之上。只测「两类都渲染了」分不出先后，
  // 所以直接比播报区内按钮的 DOM 顺序。
  it("puts awaiting above finished", () => {
    render(<DynamicIsland model={awaitingAndFinished} now={NOW} onOpen={() => {}} />);
    const confirmRow = screen.getByTestId("island-confirm-row");
    const finishedRow = screen.getByTestId("island-finished-row");
    expect(confirmRow.textContent).toContain("重构登录模块");
    expect(finishedRow.textContent).toContain("迁移数据库");
    // DOCUMENT_POSITION_FOLLOWING = 已完成行排在等审批行之后。
    expect(
      confirmRow.compareDocumentPosition(finishedRow) & Node.DOCUMENT_POSITION_FOLLOWING,
    ).toBeTruthy();
  });

  // 两类条目共用一个播报区：审批到来时要被读出来，与完成提示同一语义。
  it("keeps awaiting rows inside the same live region as finished", () => {
    render(<DynamicIsland model={awaitingAndFinished} now={NOW} onOpen={() => {}} />);
    const region = screen.getByRole("status");
    expect(region.textContent).toContain("重构登录模块");
    expect(region.textContent).toContain("迁移数据库");
  });

  // 决策 6：点等审批行与点完成项同一条路径——打开该会话并前置主窗口。
  it("reports the clicked awaiting thread id", () => {
    const onOpen = vi.fn();
    render(<DynamicIsland model={awaitingOnly} now={NOW} onOpen={onOpen} />);
    fireEvent.click(screen.getByText("重构登录模块"));
    expect(onOpen).toHaveBeenCalledWith("p1");
  });

  // 形状跟着「有没有待确认条目」走：只有运行中时是胶囊，出现等审批就是多行。
  it("uses the multi-row shape when only awaiting exists", () => {
    const { container } = render(
      <DynamicIsland model={awaitingOnly} now={NOW} onOpen={() => {}} />,
    );
    // `firstChild` 静态类型是 `ChildNode`，没有 `className`，断言成元素再读。
    expect((container.firstChild as HTMLElement).className).toContain("rounded-2xl");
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
          awaiting: [],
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
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} intervalMs={1000} />);
    const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;
    // 翻页中轨道会同时渲染「当前 + 下一」两行，用 getByText 命中的是「有没有」
    // 而不是「落地没落地」。第一行才是已经停稳的那条，必须用它断言。
    const landed = () => track().firstElementChild?.textContent ?? "";
    expect(landed()).toBe("重构登录模块");
    // 时间到只是开始上移，还没落地：第一行仍是旧标题。
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    expect(track().style.transform).toContain("-1lh");
    expect(landed()).toBe("重构登录模块");
    act(() => {
      fireEvent.transitionEnd(track());
    });
    expect(landed()).toBe("修复打包脚本");
    expect(track().style.transform).toBe("translateY(0px)");
    // 走完一圈回到第一条。
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    act(() => {
      fireEvent.transitionEnd(track());
    });
    expect(landed()).toBe("重构登录模块");
  });

  it("pauses while hovered and resumes after leaving", () => {
    vi.useFakeTimers();
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} intervalMs={1000} />);
    const root = container.firstElementChild as HTMLElement;
    const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;
    const landed = () => track().firstElementChild?.textContent ?? "";
    fireEvent.mouseEnter(root);
    act(() => {
      vi.advanceTimersByTime(5000);
    });
    // 悬停期间一个字节都不许动：既没开始上移，第一行也没换。
    expect(landed()).toBe("重构登录模块");
    expect(track().style.transform).toBe("translateY(0px)");
    fireEvent.mouseLeave(root);
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    // 恢复后同样要等翻页动画结束才落地。
    act(() => {
      fireEvent.transitionEnd(track());
    });
    expect(landed()).toBe("修复打包脚本");
  });

  it("opens the thread currently displayed, not the first one", () => {
    vi.useFakeTimers();
    const onOpen = vi.fn();
    const { container } = render(<RunningMarquee items={two} onOpen={onOpen} intervalMs={1000} />);
    const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;
    act(() => {
      vi.advanceTimersByTime(1000);
    });
    // 翻页要等动画结束才落地，否则点的还是「正在移走」的那一条。
    act(() => {
      fireEvent.transitionEnd(track());
    });
    expect(track().firstElementChild?.textContent).toBe("修复打包脚本");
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

/**
 * 翻页语义：时间到不等于立刻换文本，而是「开始上移 → 动画结束才换」。
 * 这组用例钉住三件事：只向上翻、末尾无缝回绕、列表中途变短要立刻回位。
 */
describe("RunningMarquee 翻页", () => {
  const three: IslandRunning[] = [
    { threadId: "r1", title: "第一条" },
    { threadId: "r2", title: "第二条" },
    { threadId: "r3", title: "第三条" },
  ];

  it("advances upward and lands on the next title after each interval", () => {
    vi.useFakeTimers();
    try {
      const { container } = render(<RunningMarquee items={three} onOpen={() => {}} />);
      const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;

      // 首帧在第一条，轨道无偏移。
      expect(track().style.transform).toBe("translateY(0px)");
      expect(track().textContent).toContain("第一条");

      // 推进一个间隔：进入 moving，轨道上移一行。
      act(() => {
        vi.advanceTimersByTime(4000);
      });
      expect(track().style.transform).toContain("-1lh");

      // 动画结束（transitionend）后才推进索引并归零。
      act(() => {
        fireEvent.transitionEnd(track());
      });
      expect(track().style.transform).toBe("translateY(0px)");
      expect(track().textContent).toContain("第二条");
    } finally {
      vi.useRealTimers();
    }
  });

  it("disables the transition while idle so landing is instant", () => {
    // 实测过的坑：idle 也带 transition 时，落地瞬间「两行变一行 + 偏移从 -1lh
    // 归零」会被当成一次新的过渡，先出现整帧全空白，再从上方滑回来（Chrome 逐帧
    // 采样 min visible ratio 掉到 0）。归零必须瞬时完成。
    vi.useFakeTimers();
    try {
      const { container } = render(<RunningMarquee items={three} onOpen={() => {}} />);
      const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;

      // 静止时没有过渡。
      expect(track().style.transition).toBe("none");

      // 翻页中必须有过渡，否则动画根本不会发生。
      act(() => {
        vi.advanceTimersByTime(4000);
      });
      expect(track().style.transform).toContain("-1lh");
      expect(track().style.transition).toContain("260ms");

      // 落地后回到「无过渡」，下一次归零才不会补一段反向动画。
      act(() => {
        fireEvent.transitionEnd(track());
      });
      expect(track().style.transition).toBe("none");
    } finally {
      vi.useRealTimers();
    }
  });

  it("wraps from the last title back to the first without a gap", () => {
    vi.useFakeTimers();
    try {
      const { container } = render(<RunningMarquee items={three} onOpen={() => {}} />);
      const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;
      const landed = () => track().firstElementChild?.textContent ?? "";
      // 第一条 → 第三条逐格落地。
      const expected = ["第二条", "第三条", "第一条"];
      for (const next of expected) {
        act(() => {
          vi.advanceTimersByTime(4000);
        });
        act(() => {
          fireEvent.transitionEnd(track());
        });
        // 三条走完一圈回到第一条。用第一行断言，避免「两行都在 DOM」蒙过去。
        expect(landed()).toBe(next);
      }
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not animate when prefers-reduced-motion is set", () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query.includes("prefers-reduced-motion"),
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    vi.useFakeTimers();
    try {
      const { container } = render(<RunningMarquee items={three} onOpen={() => {}} />);
      const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;
      act(() => {
        vi.advanceTimersByTime(4000);
      });
      // 不进入 moving：既没有偏移，也没有过渡。
      expect(track().style.transform).toBe("translateY(0px)");
      expect(track().style.transition).toBe("none");
      expect(track().textContent).toContain("第二条");
    } finally {
      vi.useRealTimers();
      vi.unstubAllGlobals();
    }
  });

  it("resets to idle when the list shrinks mid-animation", () => {
    vi.useFakeTimers();
    try {
      const { container, rerender } = render(<RunningMarquee items={three} onOpen={() => {}} />);
      const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;
      act(() => {
        vi.advanceTimersByTime(4000);
      });
      expect(track().style.transform).toContain("-1lh");

      rerender(<RunningMarquee items={[{ threadId: "r9", title: "只剩一条" }]} onOpen={() => {}} />);
      // 列表换了必须立刻回到 idle，否则会滑到一个错位的目标。
      expect(track().style.transform).toBe("translateY(0px)");
      expect(track().textContent).toContain("只剩一条");
    } finally {
      vi.useRealTimers();
    }
  });

  // 兜底：`transitionend` 在元素被隐藏、过渡被跳过或标签页节流时不触发。
  // 没有兜底会永久卡在 moving（轨道停在 -1lh，索引永不前进）。
  it("recovers even when transitionend never fires", () => {
    vi.useFakeTimers();
    try {
      const { container } = render(<RunningMarquee items={three} onOpen={() => {}} />);
      const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;
      act(() => {
        vi.advanceTimersByTime(4000);
      });
      expect(track().style.transform).toContain("-1lh");
      // 只推进时间，绝不派发 transitionEnd：必须靠兜底定时器自行落地。
      act(() => {
        vi.advanceTimersByTime(400);
      });
      expect(track().style.transform).toBe("translateY(0px)");
      expect(track().textContent).toContain("第二条");
    } finally {
      vi.useRealTimers();
    }
  });

  it("does not run a timer for a single item", () => {
    vi.useFakeTimers();
    try {
      const { container } = render(
        <RunningMarquee items={[{ threadId: "r1", title: "唯一" }]} onOpen={() => {}} />,
      );
      act(() => {
        vi.advanceTimersByTime(20000);
      });
      // 单条不翻页：没有 moving、没有偏移堆积。
      const track = container.querySelector("[data-marquee-track]") as HTMLElement;
      expect(track.style.transform).toBe("translateY(0px)");
    } finally {
      vi.useRealTimers();
    }
  });
});

describe("RunningMarquee 运行指示器", () => {
  const two: IslandRunning[] = [
    { threadId: "r1", title: "重构登录模块" },
    { threadId: "r2", title: "修复打包脚本" },
  ];

  afterEach(() => {
    vi.unstubAllGlobals();
  });

  const spinnerOf = (container: HTMLElement) =>
    container.querySelector("[data-island-spinner]") as HTMLElement | null;

  it("renders a ring matching the sidebar indicator", () => {
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} />);
    const spinner = spinnerOf(container);
    expect(spinner).toBeTruthy();
    // 与 ThreadSidebar.tsx 的 StatusBadge 同一形态、同一尺寸（spec §3）。
    const className = spinner!.className;
    expect(className).toContain("size-3");
    expect(className).toContain("rounded-full");
    expect(className).toContain("border-2");
    expect(className).toContain("border-t-fg");
  });

  it("no longer renders the static half-circle character", () => {
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} />);
    // 防止只改了一半：字符留着、圆环也加上了。
    expect(container.textContent ?? "").not.toContain("◐");
  });

  it("drives the spin with WAAPI (no CSS class) when the API is available", () => {
    const created: Element[] = [];
    // 桩必须装在 render 之前：`useSpinPhase` 走 `useLayoutEffect`，渲染提交阶段
    // 就会调用 `element.animate`。
    (Element.prototype as unknown as { animate?: unknown }).animate = function (this: Element) {
      created.push(this);
      return { currentTime: 0, cancel() {} } as unknown as Animation;
    };
    try {
      const { container } = render(<RunningMarquee items={two} onOpen={() => {}} />);
      const spinner = spinnerOf(container)!;
      // 钉住主驱动：真的是圆环节点被 WAAPI 转动，而不是「碰巧长得像」。
      expect(created).toContain(spinner);
      // 只有一个驱动：WAAPI，不能再叠 CSS 类名。
      expect(spinner.className).not.toContain("animate-spin");
    } finally {
      delete (Element.prototype as unknown as { animate?: unknown }).animate;
    }
  });

  it("falls back to a motion-safe CSS spin where WAAPI is unavailable", () => {
    // jsdom 没有 element.animate，supportsWaapi() 为 false，必须走兜底；
    // 且兜底类名要带 motion-safe: 前缀（既有测试禁止裸 animate-*）。
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} />);
    expect(spinnerOf(container)!.className).toContain("motion-safe:animate-spin");
  });

  it("keeps the ring but does not spin under prefers-reduced-motion", () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query.includes("prefers-reduced-motion"),
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    const { container } = render(<RunningMarquee items={two} onOpen={() => {}} />);
    const spinner = spinnerOf(container);
    // 静止保留：不隐藏、不换图标（spec §5）。
    expect(spinner).toBeTruthy();
    expect(spinner!.className).not.toContain("animate-spin");
  });
});
