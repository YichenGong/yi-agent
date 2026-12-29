import { describe, it, expect } from "vitest";
import {
  nextWindow,
  decideTrimStart,
  cycleBudget,
  DEFAULT_LIMITS,
  type WindowState,
  type VisibleRange,
  type WindowLimits,
} from "./transcriptWindow";
import type { WindowMeasurement } from "./transcriptGeometry";

const L: WindowLimits = DEFAULT_LIMITS;

/* gap 是**有符号**的：`gapTopPx = firstTop - viewTop`，`gapBottomPx =
   viewBottom - lastBottom`。0 表示贴住边界，负值表示视口已越过边界。
   所以「离得很远」在两侧都写成负数，不要再抄旧的无符号距离写法。 */

/** 视口停在挂载区顶部：顶边贴住（0），底边还在视口下方很远（负）。 */
const atWindowTop = (w: WindowState): VisibleRange => ({
  first: w.start,
  last: w.start + 10,
  gapTopPx: 0,
  gapBottomPx: -5000,
});

/** 视口停在挂载区底部：顶边已在视口上方很远（负），底边贴住（0）。 */
const atWindowBottom = (w: WindowState): VisibleRange => ({
  first: w.end - 10,
  last: w.end - 1,
  gapTopPx: -5000,
  gapBottomPx: 0,
});

describe("nextWindow / 冷启动", () => {
  it("initial window covers initialSize entries within bounds", () => {
    const cases: Array<[string, number, WindowState]> = [
      ["只挂 initialSize 条，并处在跟随状态", 3000, { start: 2940, end: 3000, following: true }],
      ["会话比首屏短时全挂，不越界", 7, { start: 0, end: 7, following: true }],
      ["空会话返回空窗口", 0, { start: 0, end: 0, following: true }],
    ];
    for (const [label, itemCount, expected] of cases) {
      expect(nextWindow({ current: null, itemCount, limits: L, visible: null }), label).toEqual(expected);
    }
  });

  it("冷启动不翻页：用户在底部，顶边在视口上方（gapTopPx 为负）", () => {
    const w = nextWindow({ current: null, itemCount: 3000, limits: L, visible: null });
    // 60 条 * 40px = 2400px，视口 800px，所以顶边在视口上方 1600px。
    const grown = nextWindow({
      current: w,
      itemCount: 3000,
      limits: L,
      visible: { first: 2990, last: 2999, gapTopPx: -1600, gapBottomPx: 0 },
    });
    expect(grown).toEqual(w);
  });
});

describe("nextWindow / 向上分页", () => {
  it("视口触到挂载区顶边时追加一页，following 转假", () => {
    const w = nextWindow({ current: null, itemCount: 3000, limits: L, visible: null });
    const paged = nextWindow({ current: w, itemCount: 3000, limits: L, visible: atWindowTop(w) });
    // 一页 = 100 条：首屏 60 + 一页 100 正好填满 160 的预算，首翻不裁剪。
    expect(paged.start).toBe(3000 - L.initialSize - L.pageSize);
    expect(paged.end).toBe(3000);
    expect(paged.following).toBe(false);
    expect(paged.end - paged.start).toBe(L.initialSize + L.pageSize);
    expect(paged.end - paged.start).toBe(L.maxMounted);
  });

  it("翻一页就停：补偿后的 gap 回到阈值外，连续两次调用不再翻", () => {
    const w = nextWindow({ current: null, itemCount: 3000, limits: L, visible: null });
    const paged = nextWindow({ current: w, itemCount: 3000, limits: L, visible: atWindowTop(w) });
    const again = nextWindow({
      current: paged,
      itemCount: 3000,
      limits: L,
      // 补偿后视口仍在原来那几条上：上方新挂载的一页（100 条）在视口上方（负），
      // 下方还有内容在视口下方（负）。
      visible: { first: 2860, last: 2870, gapTopPx: -2500, gapBottomPx: -900 },
    });
    expect(again).toEqual(paged);
  });

  it("已经到 0 就不再减", () => {
    const w: WindowState = { start: 0, end: L.maxMounted, following: false };
    const paged = nextWindow({ current: w, itemCount: 3000, limits: L, visible: atWindowTop(w) });
    expect(paged.start).toBe(0);
  });
});

describe("nextWindow / 卸载", () => {
  it("视口贴着顶边且已超限：截 end，不卸用户正在读的 start 侧", () => {
    // 视口贴着挂载区顶边（gapTopPx=0）说明用户正在往上读。此时若超限，
    // 必须截 end：截 start 会把刚翻出来、正在看的历史立刻卸掉。
    // 不断言具体数字（规则 5 会先再翻一页，再截断），只断言不变量：
    //   宽度恰好「预算减去 tail 名额」，且 end 被裁到 3000 以下。
    //
    // **必须是 `maxMounted - 1` 而不是 `maxMounted`**：裁剪把 `end` 推到 3000
    // 以下之后，恒挂的 `LiveTail` 就落在窗口外，成为第 `maxMounted + 1` 条。历史
    // 占满 `maxMounted` 会让实际 DOM 变成 `maxMounted + 1`（真实回归见 D01：
    // `mounted 401 must stay within the DOM budget`）。
    //
    // 起点故意取「贴到末尾、正好一个预算宽」的可达窗口：上翻一页后裁剪先把
    // `end` 推离末尾（此时还按 0 个 tail 名额算），下一轮才把 tail 名额补回来。
    const before: WindowState = { start: 3000 - L.maxMounted, end: 3000, following: true };
    const w = nextWindow({ current: before, itemCount: 3000, limits: L, visible: atWindowTop(before) });
    expect(w.end - w.start).toBe(L.maxMounted - 1);
    expect(w.end).toBeLessThan(3000);
    expect(w.start).toBeLessThan(before.start);
  });

  it("decideTrimStart picks the side to trim across viewport and pagination states", () => {
    // 覆盖 `gapBottomPx` 分支：底边贴住视口底，说明用户刚往下翻，
    // 上方那批旧内容才是该让位的。
    // 覆盖距离比较分支（gapTopPx / gapBottomPx 都超阈值的路径）。
    // 同一分支的反向用例。缺了这条，比较符号写反也测不出来。
    const cases: Array<{
      label: string;
      input: { following: boolean; visible: VisibleRange | null; start: number; end: number; limits: WindowLimits };
      expected: boolean;
    }> = [
      {
        label: "following 为真 -> 截 start",
        input: {
          following: true,
          visible: { first: 100, last: 110, gapTopPx: -5000, gapBottomPx: -5000 },
          start: 0,
          end: 500,
          limits: L,
        },
        expected: true,
      },
      {
        label: "未测量 -> 保守截 start",
        input: { following: false, visible: null, start: 0, end: 500, limits: L },
        expected: true,
      },
      {
        label: "刚向下分页（底边贴住）-> 截 start",
        input: {
          following: false,
          visible: { first: 2500, last: 2510, gapTopPx: -5000, gapBottomPx: 0 },
          start: 0,
          end: 3000,
          limits: L,
        },
        expected: true,
      },
      {
        label: "两端都远离 -> 截掉离视口更远的一侧 (上方更远 -> 截 start)",
        input: {
          following: false,
          visible: { first: 2500, last: 2510, gapTopPx: -5000, gapBottomPx: -5000 },
          start: 0,
          end: 3000,
          limits: L,
        },
        expected: true,
      },
      {
        label: "视口靠近 start -> 截 end（方向必须反过来）",
        input: {
          following: false,
          visible: { first: 200, last: 210, gapTopPx: -5000, gapBottomPx: -5000 },
          start: 0,
          end: 3000,
          limits: L,
        },
        expected: false,
      },
      {
        label: "刚向上分页 -> 截 end（即使视口离 start 更近）",
        input: {
          following: false,
          visible: { first: 5, last: 15, gapTopPx: 0, gapBottomPx: -9000 },
          start: 0,
          end: 500,
          limits: L,
        },
        expected: false,
      },
    ];
    for (const { label, input, expected } of cases) {
      expect(decideTrimStart(input), label).toBe(expected);
    }
  });
});

describe("nextWindow / 底部跟随稳定性（回归）", () => {
  it("用户不滚动时连续多次测量必须稳定，不得自己上翻", () => {
    // 回归用例：gap 曾被夹到 ≥0，导致「顶边在视口上方」被读成「翻到顶了」，
    // 窗口逐帧上翻再跳回，形成永不收敛的抖动。
    const ROW = 40;
    const VIEWPORT = 800;
    let w = nextWindow({ current: null, itemCount: 3251, limits: L, visible: null });
    const first = { ...w };
    let scrollTop = (w.end - w.start) * ROW - VIEWPORT; // 贴底

    for (let i = 0; i < 6; i += 1) {
      const mounted = w.end - w.start;
      const visible = {
        first: w.start,
        last: w.end - 1,
        gapTopPx: 0 - scrollTop, // 顶边相对视口顶（负 = 已在视口上方）
        gapBottomPx: scrollTop + VIEWPORT - mounted * ROW,
      };
      const next = nextWindow({ current: w, itemCount: 3251, limits: L, visible });
      expect(next).toEqual(w); // 每一次都必须原地不动
      w = next;
    }
    expect(w).toEqual(first);
    expect(w.following).toBe(true);
  });
});

describe("nextWindow / 增长与收缩", () => {
  it("following 为真时 itemCount 增长，end 跟上、start 不动", () => {
    const before: WindowState = { start: 2940, end: 3000, following: true };
    const w = nextWindow({ current: before, itemCount: 3050, limits: L, visible: null });
    expect(w.start).toBe(2940);
    expect(w.end).toBe(3050);
    expect(w.following).toBe(true);
  });

  it("following 为假时 itemCount 增长，end 不动", () => {
    const before: WindowState = { start: 500, end: 560, following: false };
    const w = nextWindow({ current: before, itemCount: 3000, limits: L, visible: null });
    expect(w).toEqual(before);
  });

  it("收缩到窗口起点之前时重置为尾部小窗口，不留空窗口", () => {
    const before: WindowState = { start: 2940, end: 3000, following: true };
    const w = nextWindow({ current: before, itemCount: 30, limits: L, visible: null });
    expect(w).toEqual({ start: 0, end: 30, following: true });
  });

  it("refills trailing window to initialSize when itemCount shrinks while following", () => {
    // 197 条缩到 97 条（如收起尾部活跃回合），原 start=95 < 97：
    // 若不回拉 start，窗口会被锁在 [95, 97) 仅 2 条并留下 95*medianH 的空白 spacerTop。
    const next = nextWindow({
      current: { start: 95, end: 197, following: true },
      itemCount: 97,
      limits: DEFAULT_LIMITS,
      visible: { first: 95, last: 96, gapTopPx: 0, gapBottomPx: 0 },
      following: true,
    });
    expect(next).toEqual({
      start: 97 - DEFAULT_LIMITS.initialSize,
      end: 97,
      following: true,
    });

    // 再推一帧依然稳定，不乒乓、不裁尾。
    const settled = nextWindow({
      current: next,
      itemCount: 97,
      limits: DEFAULT_LIMITS,
      visible: { first: 37, last: 96, gapTopPx: 0, gapBottomPx: 0 },
      following: true,
    });
    expect(settled).toEqual(next);
  });
});

describe("nextWindow / focus 定点开窗", () => {
  it("focus 把目标包进窗口，且不吸到尾部", () => {
    const w = nextWindow({
      current: null,
      itemCount: 3000,
      limits: L,
      visible: null,
      focus: { index: 500, before: 20, after: 60 },
    });
    expect(w.start).toBe(480);
    expect(w.end).toBe(561);
    expect(w.following).toBe(false);
  });

  it("focus 后正常调用不会一步跳到尾部", () => {
    const focused = nextWindow({
      current: null,
      itemCount: 3000,
      limits: L,
      visible: null,
      focus: { index: 500, before: 20, after: 60 },
    });
    const next = nextWindow({
      current: focused,
      itemCount: 3000,
      limits: L,
      visible: { first: 490, last: 520, gapTopPx: -5000, gapBottomPx: -3000 },
    });
    expect(next).toEqual(focused);
  });

  it("向下分页扩到尾部后**不**自动恢复跟随（意图只由用户显式给出）", () => {
    let w = nextWindow({
      current: null,
      itemCount: 800,
      limits: L,
      visible: null,
      focus: { index: 100, before: 20, after: 60 },
    });
    expect(w.following).toBe(false);
    for (let i = 0; i < 10; i += 1) {
      w = nextWindow({
        current: w,
        itemCount: 800,
        limits: L,
        visible: atWindowBottom(w),
      });
    }
    expect(w.end).toBe(800);
    // 读到底部 ≠ 用户要贴底：自动转真会让「翻历史」在中段被新输出拽走。
    expect(w.following).toBe(false);
  });

  it("显式 following:true 时扩到尾部并持续跟住新增", () => {
    let w: WindowState = { start: 700, end: 800, following: true };
    w = nextWindow({ current: w, itemCount: 860, limits: L, visible: null, following: true });
    expect(w).toEqual({ start: 700, end: 860, following: true });
  });
});

describe("nextWindow / tail 名额与单方向", () => {
  it("最大挂载数含 LiveTail：tail 在窗口外时历史只占 maxMounted - 1", () => {
    // 满预算窗口（160 条）但没贴到末尾：真实路径是「翻满一页又稍微上移」，
    // 此时 tail 落在窗口外，仍要给它留一个名额。
    const before: WindowState = { start: 0, end: L.maxMounted, following: false };
    const w = nextWindow({
      current: before,
      itemCount: 5000,
      limits: L,
      visible: { first: 100, last: 110, gapTopPx: -5000, gapBottomPx: -5000 },
      following: false,
    });
    // 满预算的历史行 + 恒挂 tail 会把实际 DOM 顶到 maxMounted + 1；必须给 tail
    // 留 1 个名额。
    expect(w.end - w.start).toBe(L.maxMounted - 1);
    expect(w.end).toBe(L.maxMounted);
    expect(w.end).toBeLessThan(5000);
  });

  it("读到底（end===itemCount）时 tail 就在窗口内，历史可用满 maxMounted", () => {
    const before: WindowState = { start: 0, end: L.initialSize, following: false };
    const w = nextWindow({
      current: before,
      // 会话正好一整个预算长：一次向下分页就贴到末尾，tail 落在窗口内不占名额，
      // 因此可以吃满 `maxMounted` 而不是 `maxMounted - 1`。
      itemCount: L.maxMounted,
      limits: L,
      visible: { first: 100, last: 110, gapTopPx: -5000, gapBottomPx: 0 },
      following: false,
      direction: "down",
    });
    expect(w.end).toBe(L.maxMounted);
    expect(w.end - w.start).toBe(L.maxMounted);
  });

  it("裁剪把 end 从末尾推开后，tail 名额必须重新计入", () => {
    // 真实回归（D01）：窗口原本贴到末尾（`end === itemCount`），此时 tail 就在
    // 窗口内，历史可用满预算。但一次上翻把 `start` 减了一页，随即触发裁剪：
    // `end` 被推离末尾，恒挂的 `LiveTail` 于是重新变成「窗口外的第 maxMounted+1 条」。
    //
    // 旧实现用**裁剪前**的 `end` 算 tail 名额（那时 `end === itemCount`，判为 0），
    // 裁剪后就不再回看，结果 DOM 里 maxMounted 条历史 + 1 条 tail，超出预算一格。
    const before: WindowState = { start: 40, end: 200, following: false };
    const w = nextWindow({
      current: before,
      itemCount: 200,
      limits: L,
      visible: { first: 5, last: 15, gapTopPx: 0, gapBottomPx: -5000 },
      following: false,
      direction: "up",
    });
    // 裁剪后 `end < itemCount`，tail 要占一个名额，历史只能留 maxMounted - 1。
    expect(w.end).toBeLessThan(200);
    expect(w.end - w.start).toBe(L.maxMounted - 1);
  });

  it("direction=up 时即使底边也贴住，本周期也不向下开窗", () => {
    const before: WindowState = { start: 1000, end: 1000 + L.initialSize, following: false };
    const both = { first: 1000, last: 1059, gapTopPx: 0, gapBottomPx: 0 };
    const up = nextWindow({ current: before, itemCount: 5000, limits: L, visible: both, following: false, direction: "up" });
    // 向上翻一页（start 减 100）；随后按含 tail 的实际 DOM 上限裁到 maxMounted - 1。
    // 视口贴着历史顶边，所以裁掉的是下方（end）——不卸用户正在读的一侧。
    expect(up.start).toBe(900);
    expect(up.end - up.start).toBe(L.maxMounted - 1);
    expect(up.end - up.start).toBe(159);
    const down = nextWindow({ current: before, itemCount: 5000, limits: L, visible: both, following: false, direction: "down" });
    // 向下开一页；顶边仍贴住视口顶，按上限裁掉远离视口的 end 侧。tail 在窗口外，
    // 所以两种方向最后都停在 maxMounted - 1。
    expect(down.start).toBe(1000);
    expect(down.end).toBe(1000 + L.maxMounted - 1);
    expect(down.end).toBe(1159);
    expect(down.end - down.start).toBe(L.maxMounted - 1);
  });

  it("cycleBudget 是 ceil(N/page)+2，不是无限滚", () => {
    expect(cycleBudget(600, 100)).toBe(8);
    expect(cycleBudget(3000, 100)).toBe(32);
    expect(cycleBudget(0, 100)).toBe(3);
  });

  it("history 边界被远处的 tail 掩盖时必须继续向下开窗（回归）", () => {
    // 旧实现取首末挂载行 => 历史底边 + tail 底边；tail 在视口内让
    // gapBottomPx 看起来非负，窗口就停住不动，只能靠切走再切回触发。
    const before: WindowState = { start: 100, end: 199, following: false };
    const m: WindowMeasurement = {
      visible: { first: 999, last: 999 },
      history: { first: 100, last: before.end - 1, gapTopPx: -800, gapBottomPx: 2300 },
      tailVisible: true,
      viewportTop: 5000,
      viewportBottom: 5800,
    };
    const w = nextWindow({ current: before, itemCount: 600, limits: L, visible: m, following: false });
    // 向下补一页（+100）后裁到含 tail 的预算：end 推进到 start + 159，而不是原地不动。
    expect(w.end).toBeGreaterThan(before.end);
    expect(w.end).toBe(100 + L.maxMounted - 1);
    expect(w.start).toBe(100);
  });
});

describe("nextWindow / 不变量", () => {
  it("连续上翻 12 页：挂载数恒 ≤ maxMounted、start 单调递减、无回翻", () => {
    let w = nextWindow({ current: null, itemCount: 5000, limits: L, visible: null });
    w = nextWindow({ current: w, itemCount: 5000, limits: L, visible: atWindowTop(w) });
    let prevStart = w.start;
    for (let i = 0; i < 12; i += 1) {
      const next = nextWindow({
        current: w,
        itemCount: 5000,
        limits: L,
        visible: atWindowTop(w),
      });
      expect(next.end - next.start).toBeLessThanOrEqual(L.maxMounted);
      expect(next.start).toBeLessThan(prevStart);
      expect(next.end).toBeLessThanOrEqual(w.end);
      prevStart = next.start;
      w = next;
    }
  });

  it("任何输入下区间都合法", () => {
    const cases: Array<WindowState | null> = [
      null,
      { start: 0, end: 0, following: true },
      { start: 5, end: 5, following: false },
      { start: 2999, end: 3000, following: true },
      { start: 0, end: 3000, following: false },
    ];
    for (const current of cases) {
      for (const itemCount of [0, 1, 30, 3000]) {
        const w = nextWindow({ current, itemCount, limits: L, visible: null });
        expect(w.start).toBeGreaterThanOrEqual(0);
        expect(w.end).toBeLessThanOrEqual(itemCount);
        expect(w.start).toBeLessThanOrEqual(w.end);
      }
    }
  });
});

describe("nextWindow / 外部权威 following=true 禁止反向 up 翻页与裁尾", () => {
  it("贴底跟随且挂载 DOM 矮于视口+buffer 时不触发 up 翻页、不裁尾、不乒乓", () => {
    // 复现真实场景：itemCount=232 (> maxMounted=160)，已完结回合折叠导致末尾窗口
    // 实际 DOM 高度不足，测得 gapTopPx >= -bufferPx，但滚动协调器仍报 following=true。
    const itemCount = 232;
    let w = nextWindow({
      current: null,
      itemCount,
      limits: L,
      visible: null,
      following: true,
    });
    expect(w).toEqual({ start: itemCount - L.initialSize, end: itemCount, following: true });

    for (let frame = 0; frame < 6; frame += 1) {
      w = nextWindow({
        current: w,
        itemCount,
        limits: L,
        visible: { first: w.start, last: w.end - 1, gapTopPx: 0, gapBottomPx: 0 },
        following: true,
      });
      expect(w.end).toBe(itemCount);
      expect(w.following).toBe(true);
      expect(w.start).toBe(itemCount - L.initialSize);
    }
  });

  it("用户向上滚动令外部 following 变为 false 后，同样几何下正常向上翻页", () => {
    const itemCount = 232;
    const initial: WindowState = {
      start: itemCount - L.initialSize,
      end: itemCount,
      following: true,
    };
    const paged = nextWindow({
      current: initial,
      itemCount,
      limits: L,
      visible: { first: initial.start, last: initial.end - 1, gapTopPx: 0, gapBottomPx: -2000 },
      following: false,
    });
    expect(paged.start).toBe(Math.max(0, initial.start - L.pageSize));
    expect(paged.following).toBe(false);
  });
});
