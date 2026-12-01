/** @vitest-environment jsdom */
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { DynamicIsland } from "./DynamicIsland";
import { RunningMarquee } from "./RunningMarquee";
import type { IslandModel, IslandRunning } from "../lib/island/model";
import type { ScreenNotchInfo } from "../lib/island/notch";

const NOW = 1_700_000_000_000;

const empty: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

const runningOnly: IslandModel = {
  awaiting: [],
  running: [
    { slot: "local", threadId: "r1", title: "重构登录模块" },
    { slot: "local", threadId: "r2", title: "修复打包脚本" },
  ],
  finished: [],
  finishedOverflow: 0,
};

const finishedOnly: IslandModel = {
  awaiting: [],
  running: [],
  finished: [
    { slot: "local", threadId: "f1", title: "迁移数据库", outcome: "failed", completedAt: NOW - 60_000 },
    { slot: "local", threadId: "f2", title: "补测试", outcome: "completed", completedAt: NOW - 120_000 },
  ],
  finishedOverflow: 1,
};

const mixed: IslandModel = {
  awaiting: [],
  running: [{ slot: "local", threadId: "r1", title: "重构登录模块" }],
  finished: [{ slot: "local", threadId: "f1", title: "迁移数据库", outcome: "completed", completedAt: NOW - 60_000 }],
  finishedOverflow: 0,
};

/** 只有一条等审批：岛必须显示，且是「待确认」类条目。 */
const awaitingOnly: IslandModel = {
  awaiting: [{ slot: "local", threadId: "p1", title: "重构登录模块", awaitingSince: NOW - 120_000 }],
  running: [],
  finished: [],
  finishedOverflow: 0,
};

/** 等审批与已完成并存：用来钉顺序与共用播报区。 */
const awaitingAndFinished: IslandModel = {
  awaiting: [{ slot: "local", threadId: "p1", title: "重构登录模块", awaitingSince: NOW - 120_000 }],
  running: [],
  finished: [{ slot: "local", threadId: "f1", title: "迁移数据库", outcome: "completed", completedAt: NOW - 60_000 }],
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
    // 第二个参数是槽位：远端行必须带着它跳转，否则主窗口会按 local 去解析。
    expect(onOpen).toHaveBeenCalledWith("f1", "local");
  });

  it("shows 刚才 for a just-finished item", () => {
    const justNow: IslandModel = {
      awaiting: [],
      running: [],
      finished: [{ slot: "local", threadId: "f1", title: "刚跑完", outcome: "completed", completedAt: NOW - 1000 }],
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
    expect(onOpen).toHaveBeenCalledWith("p1", "local");
  });

  // 形态由阶段决定（spec §3.1）：顶部永远平贴 y=0、无上圆角；区别只在底部
  // 圆角与是否带侧/底边框。旧实现在这里断言 `rounded-2xl`（无刘海胶囊的均匀
  // 圆角），与「贴顶包住摄像头刘海」的新形态直接冲突，故按 spec 改写：
  // 默认 phase="expanded" 时底部是 `rounded-b-[22px]` 且带边框。
  it("uses the expanded notch shape when only awaiting exists", () => {
    render(<DynamicIsland model={awaitingOnly} now={NOW} onOpen={() => {}} />);
    const body = screen.getByTestId("island-body");
    expect(body.className).toContain("rounded-b-[22px]");
    expect(body.className).toContain("bg-black");
    // 顶部必须平直：不能有任何上圆角，否则贴不到 y=0。
    expect(body.className).not.toContain("rounded-t-");
    expect(body.className).not.toContain("rounded-2xl");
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
            { slot: "local", threadId: "f1", title: "刚刚跑完", outcome: "completed", completedAt: NOW - 1000 },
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
      // SVG 元素的 `className` 是 `SVGAnimatedString` 而不是字符串（耳角是 SVG），
      // 直接 `.split` 会抛 TypeError。统一读 `class` 属性，两类节点同一口径。
      for (const className of readClassNames(node)) {
        if (className.startsWith("animate-")) offenders.push(className);
      }
    }
    expect(offenders, "use motion-safe:animate-* instead of a bare animate-*").toEqual([]);
  });

  /**
   * 耳角必须镜像对称、纯黑。几何已在实现里逐点采样验证过，这里钉住「左右都渲染
   * 且都 aria-hidden」——它们一旦进了可访问树，读屏会多念两个无意义节点。
   */
  it("renders mirrored decorative ears that stay out of the accessibility tree", () => {
    render(<DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} />);
    const left = screen.getByTestId("island-ear-left");
    const right = screen.getByTestId("island-ear-right");
    expect(left.getAttribute("aria-hidden")).toBe("true");
    expect(right.getAttribute("aria-hidden")).toBe("true");
    // 左耳贴岛体左边、右耳贴右边：DOM 顺序必须是 左耳 → 岛体 → 右耳。
    const body = screen.getByTestId("island-body");
    expect(left.compareDocumentPosition(body) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    expect(body.compareDocumentPosition(right) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
    // 两枚 SVG 各自一条纯黑 path，且路径不是同一串（不是复制粘贴的一侧）。
    const leftD = left.querySelector("path")!.getAttribute("d");
    const rightD = right.querySelector("path")!.getAttribute("d");
    expect(left.querySelector("path")!.getAttribute("fill")).toBe("#000000");
    expect(right.querySelector("path")!.getAttribute("fill")).toBe("#000000");
    expect(leftD).not.toBe(rightD);
  });
});

/** 取元素的所有类名：HTML 走 `className`，SVG 走 `SVGAnimatedString.baseVal`。 */
function readClassNames(node: Element): string[] {
  const value = node.className;
  const raw =
    typeof value === "string"
      ? value
      : (value as unknown as { baseVal?: string }).baseVal ?? "";
  return raw.split(/\s+/).filter(Boolean);
}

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
    { slot: "local", threadId: "r1", title: "重构登录模块" },
    { slot: "local", threadId: "r2", title: "修复打包脚本" },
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
    expect(onOpen).toHaveBeenCalledWith("r2", "local");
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
    { slot: "local", threadId: "r1", title: "第一条" },
    { slot: "local", threadId: "r2", title: "第二条" },
    { slot: "local", threadId: "r3", title: "第三条" },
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

      rerender(<RunningMarquee items={[{ slot: "local", threadId: "r9", title: "只剩一条" }]} onOpen={() => {}} />);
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
        <RunningMarquee items={[{ slot: "local", threadId: "r1", title: "唯一" }]} onOpen={() => {}} />,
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
    { slot: "local", threadId: "r1", title: "重构登录模块" },
    { slot: "local", threadId: "r2", title: "修复打包脚本" },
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

/**
 * 刘海形态（spec §3.2 / §3.3 / §4.2）。四块独立可测的职责：
 * 收起态三段排布与像素宽、无刘海回落、展开态顶部安全区、live region 常驻，
 * 外加收回动画结束的回调时机。
 */
describe("DynamicIsland 刘海形态", () => {
  /** 典型 14" MacBook Pro：刘海 180x38。 */
  const MBP14: ScreenNotchInfo = {
    hasNotch: true,
    notchWidth: 180,
    notchHeight: 38,
    screenWidth: 1512,
  };

  it("shows wing / notch spacer / wing in compact mode on a notch display", () => {
    render(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} screen={MBP14} phase="compact" />,
    );
    expect(screen.getByTestId("island-compact")).toBeTruthy();
    const spacer = screen.getByTestId("island-notch-spacer");
    // `Math.round(180)` -> "180px"：物理摄像头必须被原样让出来。
    expect(spacer.style.width).toBe("180px");
    // 收起态不再铺开正文：行仍在 DOM 里（播报区常驻），但被 sr-only 藏起，
    // 因此「视觉上只露两翼」靠的是祖先的 sr-only，而不是卸载内容。
    expect(screen.getByText("迁移数据库").closest(".sr-only")).toBeTruthy();
  });

  it("falls back to a compact pill without a spacer on non-notch displays", () => {
    render(<DynamicIsland model={mixed} now={NOW} onOpen={() => {}} phase="compact" />);
    expect(screen.getByTestId("island-compact")).toBeTruthy();
    // 无刘海时中间不留空洞：没有占位节点，两翼 justify-between 分居两端。
    expect(screen.queryByTestId("island-notch-spacer")).toBeNull();
    // 主体宽 200 + 两侧耳角 = 220。
    expect(screen.getByTestId("island-root").style.width).toBe("220px");
    expect(screen.getByTestId("island-body").style.width).toBe("200px");
  });

  it("expands the compact bar on click via onCompactClick", () => {
    const onCompactClick = vi.fn();
    render(
      <DynamicIsland
        model={mixed}
        now={NOW}
        onOpen={() => {}}
        screen={MBP14}
        phase="compact"
        onCompactClick={onCompactClick}
      />,
    );
    fireEvent.click(screen.getByTestId("island-compact"));
    expect(onCompactClick).toHaveBeenCalledTimes(1);
  });

  it("reserves the physical notch height as a black header above the list", () => {
    render(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} screen={MBP14} phase="expanded" />,
    );
    const header = screen.getByTestId("island-notch-header");
    // 38px：第一条任务必须落在物理摄像头下方，不被它遮住。
    expect(header.style.height).toBe("38px");
    // DOM 顺序：安全区在第一条列表行之前。
    const headerPos = header.compareDocumentPosition(screen.getByText("迁移数据库"));
    expect(headerPos & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
  });

  it("uses only a 10px top inset on non-notch displays when expanded", () => {
    render(<DynamicIsland model={mixed} now={NOW} onOpen={() => {}} phase="expanded" />);
    expect(screen.getByTestId("island-notch-header").style.height).toBe("10px");
  });

  it("keeps the live region mounted while compact so announcements are not missed", () => {
    render(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} screen={MBP14} phase="compact" />,
    );
    // 收起态必须有 role="status"，且它的祖先带着 sr-only（视觉隐藏但仍在树里）。
    const region = screen.getByRole("status");
    expect(region.closest(".sr-only")).toBeTruthy();
    expect(region.textContent).toContain("迁移数据库");
  });

  it("keeps one live region node across compact -> expanded (no remount)", () => {
    // 形态切换不能在 DOM 里重建播报区：重建即「新节点带内容插入」，
    // 读屏普遍不播报，正好丢掉「任务在等你」这条最该说的信息。
    const { rerender } = render(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} screen={MBP14} phase="compact" />,
    );
    const region = screen.getByRole("status");
    rerender(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} screen={MBP14} phase="expanded" />,
    );
    expect(screen.getByRole("status")).toBe(region);
  });

  it("reports the collapse transition end only while collapsing", () => {
    const onEnd = vi.fn();
    const { rerender } = render(
      <DynamicIsland
        model={mixed}
        now={NOW}
        onOpen={() => {}}
        screen={MBP14}
        phase="collapsing"
        onCollapseTransitionEnd={onEnd}
      />,
    );
    fireEvent.transitionEnd(screen.getByTestId("island-root"));
    expect(onEnd).toHaveBeenCalledTimes(1);

    // 展开/静止态的过渡结束不通知任何人：否则父组件会在扩窗动画期间缩窗。
    rerender(
      <DynamicIsland
        model={mixed}
        now={NOW}
        onOpen={() => {}}
        screen={MBP14}
        phase="expanded"
        onCollapseTransitionEnd={onEnd}
      />,
    );
    fireEvent.transitionEnd(screen.getByTestId("island-root"));
    expect(onEnd).toHaveBeenCalledTimes(1);
  });

  it("ignores transitionend bubbling up from a descendant while collapsing", () => {
    // `transitionend` 会冒泡。岛体的 width/border-radius 过渡结束也会冒到根节点
    // 的 handler 上；不筛 `target` 就会在子元素先结束时提前缩窗，把根节点还没
    // 跑完的宽度动画裁掉（真实表现是收起动画「跳」一下）。
    // 这条断言在没有 `event.target !== event.currentTarget` 判断时必红：用岛体
    // 派发事件，根节点 handler 会收到同一次冒泡。
    const onEnd = vi.fn();
    render(
      <DynamicIsland
        model={mixed}
        now={NOW}
        onOpen={() => {}}
        screen={MBP14}
        phase="collapsing"
        onCollapseTransitionEnd={onEnd}
      />,
    );
    fireEvent.transitionEnd(screen.getByTestId("island-body"));
    expect(onEnd).not.toHaveBeenCalled();

    // 同一阶段里根节点自己结束时仍然要通知，否则收起根本落不了地。
    fireEvent.transitionEnd(screen.getByTestId("island-root"));
    expect(onEnd).toHaveBeenCalledTimes(1);
  });

  it("forwards hover enter and leave from the island root", () => {
    // 悬停是展开的主驱动源之一（spec §4.1）：必须在根节点上就能收到，而不是
    // 只有某一条内部行可悬停。缺这一条时「移入不展开」不会让任何断言变红。
    const onMouseEnter = vi.fn();
    const onMouseLeave = vi.fn();
    render(
      <DynamicIsland
        model={mixed}
        now={NOW}
        onOpen={() => {}}
        screen={MBP14}
        phase="compact"
        onMouseEnter={onMouseEnter}
        onMouseLeave={onMouseLeave}
      />,
    );
    const root = screen.getByTestId("island-root");
    fireEvent.mouseEnter(root);
    fireEvent.mouseLeave(root);
    expect(onMouseEnter).toHaveBeenCalledTimes(1);
    expect(onMouseLeave).toHaveBeenCalledTimes(1);
  });

  it("animates width with the spec's expand easing and drops it under reduced motion", () => {
    // 过渡时长/曲线是 spec §4.2 的明文数值：展开 220ms、收起 180ms。写错不会让
    // 任何功能测试变红，只会让动画观感变形，所以单独钉住。
    const { unmount } = render(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} screen={MBP14} phase="expanded" />,
    );
    expect(screen.getByTestId("island-body").style.transition).toContain("220ms");
    expect(screen.getByTestId("island-body").style.transition).toContain("border-radius");
    unmount();

    render(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} screen={MBP14} phase="collapsing" />,
    );
    expect(screen.getByTestId("island-body").style.transition).toContain("180ms");
  });

  it("disables the transition entirely under prefers-reduced-motion", () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query.includes("prefers-reduced-motion"),
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    render(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} screen={MBP14} phase="expanded" />,
    );
    expect(screen.getByTestId("island-body").style.transition).toBe("none");
    expect(screen.getByTestId("island-root").style.transition).toBe("none");
    vi.unstubAllGlobals();
  });

  it("renders nothing when the phase is hidden", () => {
    const { container } = render(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} phase="hidden" />,
    );
    expect(container.firstChild).toBeNull();
  });

  it("uses the collapsed shape and width while collapsing", () => {
    render(
      <DynamicIsland model={mixed} now={NOW} onOpen={() => {}} screen={MBP14} phase="collapsing" />,
    );
    // 收回中：先切紧凑形态（小圆角），窗口尺寸由父组件在动画结束后再缩。
    const body = screen.getByTestId("island-body");
    expect(body.className).toContain("rounded-b-[14px]");
    // 紧凑宽度：180 + 84*2 = 348 主体，+20 耳角 = 368 总宽。
    expect(screen.getByTestId("island-root").style.width).toBe("368px");
    expect(body.style.width).toBe("348px");
  });

  it("expands to 492px total (472 body + two 10px ears)", () => {
    render(<DynamicIsland model={mixed} now={NOW} onOpen={() => {}} phase="expanded" />);
    expect(screen.getByTestId("island-root").style.width).toBe("492px");
    expect(screen.getByTestId("island-body").style.width).toBe("472px");
  });

  it("omits the divider above RunningMarquee when only running tasks exist", () => {
    const { container } = render(
      <DynamicIsland model={runningOnly} now={NOW} onOpen={() => {}} phase="expanded" />,
    );
    const body = screen.getByTestId("island-body");
    expect(body.querySelector(".border-t")).toBeNull();
    expect(container.textContent).toContain("2 个运行中");
  });

  it("shows the divider above RunningMarquee when upper items coexist with running tasks", () => {
    render(<DynamicIsland model={mixed} now={NOW} onOpen={() => {}} phase="expanded" />);
    const body = screen.getByTestId("island-body");
    expect(body.querySelector(".border-t")).toBeTruthy();
  });
});
