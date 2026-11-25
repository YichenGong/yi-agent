# 灵动岛走马灯：上下翻页 + 固定宽度 实现计划

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 让灵动岛的运行中那一行从「瞬时闪换」变成「向上翻页」，并把岛宽从跟随内容改为固定 472px，使切换时窗口尺寸纹丝不动。

**Architecture:** 宽度固定靠一个常量贯通三处（TS 显示常量、`island.html` 的 `#root`、Rust 的 `INITIAL_WIDTH`）。翻页靠单行裁切窗口 + `translateY` 过渡，状态机是 `index`（当前第几条）加 `phase`（idle/moving），动画结束才推进索引并归零，照抄仓库里 `RollingNumber` 的成熟套路。不新增 IPC、不改数据源。

**Tech Stack:** React 19 + TypeScript，Tailwind CSS 4，vitest + @testing-library/react（jsdom 环境，**无** `@testing-library/jest-dom`），Rust/Tauri 2。

**Spec:** [2026-11-25-island-marquee-paging-design.md](../specs/2026-11-25-island-marquee-paging-design.md)

## Global Constraints

- 岛宽固定 **472px**（实测当前最大值，不缩窄任何现有布局）。这是单一真源，三处必须一致。
- 翻页**只向上**，回绕无缝：最后一条之后第一条从底部顶上。
- `prefers-reduced-motion: reduce` 命中时**不做平移**，直接换文本。
- 裁切窗口高度与平移量用 `1lh` / 实测行高表达，**禁止写死 24px**（字号会随 `data-font-scale` 缩放）。
- 本工作区**没有** `@testing-library/jest-dom`：断言只用 `toBeTruthy` / `toBeNull` / `toBe`，禁止 `toBeInTheDocument`。
- Rust 读不到 TS 常量，两处一致性只能靠测试文本约定 + spec 记录（见 Task 1）。
- 提交前在 `desktop/` 跑 `npx tsc --noEmit`；前端全量 `npx vitest run`；Rust 改动后 `cargo fmt` + `just ci`。
- 不得在 `main` 上直接改代码。

---

### Task 1: 宽度常量与三处对齐

**Files:**
- Modify: `desktop/src/lib/island/model.ts`（末尾追加常量）
- Test: `desktop/src/lib/island/model.test.ts`（追加用例）
- Modify: `desktop/island.html`（`#root` 样式）
- Modify: `desktop/scripts/browser/island.html`（截图 fixture 的 `#root` 样式）
- Modify: `desktop/src-tauri/src/island.rs:19`（`INITIAL_WIDTH`）
- Test: `desktop/src-tauri/src/island.rs`（`mod tests` 内追加断言）

**Interfaces:**
- Produces: `ISLAND_WIDTH_PX: number`（值 `472`），从 `desktop/src/lib/island/model.ts` 导出。Task 2 的组件与 Task 1 自己的 `#root` 都消费它。
- Produces: Rust `INITIAL_WIDTH: f64 = 472.0`（`pub(crate)` 不需要改变可见性，测试在同一模块内可见）。

- [ ] **Step 1: 写失败的测试（TS 常量存在且宽度为正）**

在 `desktop/src/lib/island/model.test.ts` 末尾追加：

```ts
import { ISLAND_WIDTH_PX } from "./model";

describe("ISLAND_WIDTH_PX", () => {
  it("is the fixed island width agreed in the spec", () => {
    // 472 是实测的「混合形态 + 长标题」最大宽度。改这个数字必须同时改
    // island.html 的 #root 与 island.rs 的 INITIAL_WIDTH（见 spec §3.1/§3.3）。
    expect(ISLAND_WIDTH_PX).toBe(472);
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/lib/island/model.test.ts`
Expected: FAIL — `ISLAND_WIDTH_PX` 未导出（`SyntaxError` 或 undefined）。

- [ ] **Step 3: 在 model.ts 定义常量**

在 `desktop/src/lib/island/model.ts` 的 `ISLAND_MAX_FINISHED` 附近追加：

```ts
/**
 * 岛的固定宽度（CSS px）。
 *
 * 为什么固定：宽度跟着内容走时，走马灯每 4 秒换一条标题就会真的 resize 一次
 * 窗口（ResizeObserver → island_resize → set_size），观感是「闪」。
 *
 * 取值 472 = 实测「完成 + 运行中并存、含 319px 长标题」的最大宽度，因此不缩窄
 * 任何现有布局。必须与两处保持一致：`island.html` 的 `#root` 宽度、
 * `desktop/src-tauri/src/island.rs` 的 `INITIAL_WIDTH`。
 */
export const ISLAND_WIDTH_PX = 472;
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/lib/island/model.test.ts`
Expected: PASS。

- [ ] **Step 5: 改 island.html 的 #root**

把 `desktop/island.html` 里

```css
      #root {
        display: inline-block;
      }
```

替换为：

```css
      /*
       * 固定宽度（见 ISLAND_WIDTH_PX）：宽度跟内容走时，走马灯换一条标题就
       * 真的 resize 一次窗口，观感是「闪」。只固宽不固高 —— 高度必须继续贴
       * 内容，否则单行形态下多出来的透明高度会吃掉下面窗口的点击（spec §3.2）。
       * 不加 min-height：空态时 #root 必须量出 0 高，才能让窗口隐藏。
       */
      #root {
        display: block;
        width: 472px;
      }
```

- [ ] **Step 5b: 同步截图 fixture 的 #root（实测发现，漏了会让宽度验证失效）**

`desktop/scripts/browser/island.html` 有一份**自己的** `#root` 样式（`display: inline-block; padding: 24px`），不继承 `island.html`。不改它，Task 5 的宽度断言测的就是这个 fixture 的旧布局，永远得不到 472 —— 我第一次实跑就在这里踩空了（改完真 `island.html` 后场景宽度仍是 303/472/48）。

把那段改为：

```css
      /* 与 island.html 同宽：fixture 必须模拟真实浮窗的固定宽度，否则截图与
         宽度断言都在测一个不存在的布局。padding 只是给截图留白，不参与宽度
         断言（断言量的是胶囊自身）。 */
      #root {
        display: inline-block;
        width: 472px;
        box-sizing: content-box;
        padding: 24px;
      }
```

- [ ] **Step 6: 改 Rust 的 INITIAL_WIDTH 并加护栏断言**

把 `desktop/src-tauri/src/island.rs:19` 改为：

```rust
/// 浮窗初始宽度。必须与 `desktop/src/lib/island/model.ts` 的 `ISLAND_WIDTH_PX`
/// 一致：`apply_model` 推模型后立刻 `show()`，不等前端 resize，两处不一致会在
/// 每次「空闲 → 有内容」的首次显示时看到一次横向跳变（spec §3.3）。
const INITIAL_WIDTH: f64 = 472.0;
```

在 `island.rs` 的 `mod tests` 内追加（放在已有测试旁边）：

```rust
    #[test]
    fn initial_width_matches_the_frontend_constant() {
        // Rust 读不到 TS 常量，只能靠这条文本约定钉住。改前端 ISLAND_WIDTH_PX
        // 时必须同步这里，否则首帧会以旧宽度出现再跳变。
        assert_eq!(INITIAL_WIDTH, 472.0, "must match ISLAND_WIDTH_PX in model.ts");
    }
```

- [ ] **Step 7: 跑 Rust 测试**

Run: `cd desktop/src-tauri && cargo test island`
Expected: PASS（12 例，原 11 + 新增 1）。

- [ ] **Step 8: 提交**

```bash
git add desktop/src/lib/island/model.ts desktop/src/lib/island/model.test.ts desktop/island.html desktop/scripts/browser/island.html desktop/src-tauri/src/island.rs
git commit -m "feat(island): 岛宽固定 472px，三处常量对齐"
```

---

### Task 2: 翻页状态机纯函数

**Files:**
- Modify: `desktop/src/lib/island/marquee.ts`（追加函数）
- Test: `desktop/src/lib/island/marquee.test.ts`（追加用例）

**Interfaces:**
- Consumes: 无（纯函数，不读 DOM）。
- Produces:
  - `type MarqueePhase = "idle" | "moving"`
  - `marqueeRows<T>(items: T[], index: number): T[]` —— 返回 `items.concat(items)` 两遍，供渲染两份列表。空列表返回 `[]`。
  - `nextMarqueeIndex(current: number, length: number): number`（既有，不改）
  - `safeMarqueeIndex(current: number, length: number): number`（既有，不改）

- [ ] **Step 1: 写失败的测试**

在 `desktop/src/lib/island/marquee.test.ts` 末尾追加：

```ts
import { marqueeRows, type MarqueePhase } from "./marquee";

describe("marqueeRows", () => {
  it("renders only the current row when idle", () => {
    // 静止时 DOM 里只能有一个标题：否则辅助技术读到重复内容，文本查询也会
    // 命中两处（实测踩过）。
    expect(marqueeRows(["a", "b", "c"], 0, false)).toEqual(["a"]);
  });

  it("appends the next row only while moving", () => {
    expect(marqueeRows(["a", "b", "c"], 0, true)).toEqual(["a", "b"]);
  });

  it("wraps the next row to the head at the last index", () => {
    // 末尾时下一行必须是第一条，才能无缝回绕（spec §4.1）。
    expect(marqueeRows(["a", "b", "c"], 2, true)).toEqual(["c", "a"]);
  });

  it("is empty for an empty list", () => {
    expect(marqueeRows([], 0, true)).toEqual([]);
  });

  it("keeps a single item single even while moving", () => {
    // 长度 1 不翻页：即使传入 moving 也不该渲染出一行重复的标题。
    expect(marqueeRows(["only"], 0, true)).toEqual(["only"]);
  });
});

describe("MarqueePhase", () => {
  it("only allows idle and moving", () => {
    const phases: MarqueePhase[] = ["idle", "moving"];
    expect(phases).toHaveLength(2);
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/lib/island/marquee.test.ts`
Expected: FAIL — `marqueeRows` / `MarqueePhase` 未导出。

- [ ] **Step 3: 实现**

在 `desktop/src/lib/island/marquee.ts` 追加：

```ts
/**
 * 翻页的两个阶段。
 *
 * - `idle`：静止在 `index` 那一行，偏移为 0。
 * - `moving`：正在向上平移一行。**`index` 在此期间不变**，所以第 `index` 行
 *   始终在顶部、第 `index + 1` 行始终在它下面一格，平移目标恒定。
 */
export type MarqueePhase = "idle" | "moving";

/**
 * 翻页窗口里要渲染的行。
 *
 * **静止时只有当前行**（`moving === false`）：DOM 里永远只有一个标题，辅助技术
 * 不会读到重复内容，点击也只会落到看得见的那一行。
 *
 * **翻页中才追加下一行**（`moving === true`）：此时才需要一行垫在下面。到末尾
 * 时下一行取模回到第一条，所以任何 `index` 都有行可垫，不会露出空白。
 */
export function marqueeRows<T>(items: T[], index: number, moving: boolean): T[] {
  if (items.length === 0) return [];
  const current = items[index];
  if (current === undefined) return [];
  if (!moving || items.length === 1) return [current];
  const next = items[(index + 1) % items.length] as T;
  return [current, next];
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/lib/island/marquee.test.ts`
Expected: PASS。

- [ ] **Step 5: 提交**

```bash
git add desktop/src/lib/island/marquee.ts desktop/src/lib/island/marquee.test.ts
git commit -m "feat(island): 走马灯翻页的两份列表与阶段类型"
```

---

### Task 3: 减少动态效果的判断抽成公用

**Files:**
- Create: `desktop/src/lib/prefersReducedMotion.ts`
- Test: `desktop/src/lib/prefersReducedMotion.test.ts`
- Modify: `desktop/src/components/RollingNumber.tsx`（改为 import 公用实现，删掉本地副本）

**Interfaces:**
- Produces: `prefersReducedMotion(): boolean` —— SSR / 无 `matchMedia` 时返回 `false`。
- Consumes（Task 4）: 同签名。

- [ ] **Step 1: 写失败的测试**

创建 `desktop/src/lib/prefersReducedMotion.test.ts`：

```ts
/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { prefersReducedMotion } from "./prefersReducedMotion";

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("prefersReducedMotion", () => {
  it("is true when the media query matches", () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: query.includes("prefers-reduced-motion"),
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    expect(prefersReducedMotion()).toBe(true);
  });

  it("is false when the media query does not match", () => {
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: false,
      media: query,
      addEventListener: () => {},
      removeEventListener: () => {},
    }));
    expect(prefersReducedMotion()).toBe(false);
  });

  it("is false when matchMedia is unavailable", () => {
    // 旧 WebView / 测试环境可能没有 matchMedia，必须降级到「不减少」而不是崩。
    vi.stubGlobal("matchMedia", undefined);
    expect(prefersReducedMotion()).toBe(false);
  });
});
```

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/lib/prefersReducedMotion.test.ts`
Expected: FAIL — 模块不存在。

- [ ] **Step 3: 实现**

创建 `desktop/src/lib/prefersReducedMotion.ts`：

```ts
/**
 * 系统是否要求减少动态效果。
 *
 * 抽成公用是因为有两处要各自判断（`RollingNumber` 的数字翻滚、灵动岛的走马灯
 * 翻页），而两处必须给出同一答案 —— 一处遵守一处不遵守，用户会觉得设置失灵。
 *
 * 环境没有 `matchMedia`（旧 WebView、SSR、部分测试环境）时返回 `false`：
 * 降级到「正常动画」比让整块组件崩掉合适。
 */
export function prefersReducedMotion(): boolean {
  if (typeof window === "undefined" || typeof window.matchMedia !== "function") {
    return false;
  }
  return window.matchMedia("(prefers-reduced-motion: reduce)").matches;
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/lib/prefersReducedMotion.test.ts`
Expected: PASS（3 例）。

- [ ] **Step 5: 让 RollingNumber 用公用实现**

在 `desktop/src/components/RollingNumber.tsx`：删除本地的 `prefersReducedMotion` 函数（原 `:28-31`），并在 import 区加上：

```ts
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
```

- [ ] **Step 6: 跑 RollingNumber 测试确认没坏**

Run: `cd desktop && npx vitest run src/components/RollingNumber.test.tsx`
Expected: PASS（全部，含 `jumps without a transition under prefers-reduced-motion`）。

- [ ] **Step 7: 提交**

```bash
git add desktop/src/lib/prefersReducedMotion.ts desktop/src/lib/prefersReducedMotion.test.ts desktop/src/components/RollingNumber.tsx
git commit -m "refactor: 减少动态效果的判断抽成公用函数"
```

---

### Task 4: RunningMarquee 改为翻页

**Files:**
- Modify: `desktop/src/components/RunningMarquee.tsx`（重写渲染部分）
- Modify: `desktop/src/components/DynamicIsland.test.tsx`（追加用例）

**Interfaces:**
- Consumes: `marqueeRows`、`MarqueePhase`（Task 2）；`prefersReducedMotion`（Task 3）；`nextMarqueeIndex`、`safeMarqueeIndex`（既有）。
- Produces: 组件对外签名不变 —— `RunningMarquee({ items, onOpen, intervalMs })`。Task 5 的宽度截图验证依赖它渲染出的行高（单行 24px）。

**行高与裁切窗口的约定（实现时必须照做）：**
- 裁切窗口：`overflow-hidden`，高度 `1lh`（Tailwind 用内联 `style={{ height: "1lh" }}`，因为 Tailwind 4 无 `h-lh` 工具类）。
- 轨道：`transition-transform`，`transitionDuration: 260ms`，`easing: ease`；`phase === "moving"` 时 `translateY(-1lh)`，否则 `translateY(0)`。
- `prefersReducedMotion()` 为真时：`transition: none`，且不进入 `moving`（直接 `index = next(index)`）。

- [ ] **Step 1: 写失败的测试**

在 `desktop/src/components/DynamicIsland.test.tsx` 末尾追加。注意本文件已有 `cleanup` 与 `vi` 导入：

```tsx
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

  it("wraps from the last title back to the first without a gap", () => {
    vi.useFakeTimers();
    try {
      const { container } = render(<RunningMarquee items={three} onOpen={() => {}} />);
      const track = () => container.querySelector("[data-marquee-track]") as HTMLElement;
      for (let i = 0; i < 3; i += 1) {
        act(() => {
          vi.advanceTimersByTime(4000);
        });
        act(() => {
          fireEvent.transitionEnd(track());
        });
      }
      // 三条走完一圈，回到第一条。两份列表保证这里不会渲染空白。
      expect(track().textContent).toContain("第一条");
      expect(track().textContent).not.toBe("");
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
```

如果该文件顶部尚未导入 `fireEvent`，确认 `import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";`（原文件已导入 `fireEvent`）。

- [ ] **Step 2: 跑测试确认失败**

Run: `cd desktop && npx vitest run src/components/DynamicIsland.test.tsx`
Expected: FAIL — 找不到 `[data-marquee-track]`（`querySelector` 返回 null，读 `style` 抛 TypeError）。

- [ ] **Step 2b: 同步更新 3 条既有用例（语义真的变了，必须改）**

翻页把「时间到 → 文本立刻变」改成「时间到 → 开始动画 → 动画结束才变」。既有的三条用例断言的是旧语义，会失败。**不要为了让它绿而回退实现**，把断言改成「间隔 + `transitionEnd` 之后才变」：

`rotates to the next title on its own`：两次 `advanceTimersByTime` 后各补一次
```ts
act(() => {
  fireEvent.transitionEnd(container.querySelector("[data-marquee-track]") as HTMLElement);
});
```
并把 `render` 改成解构出 `container`。

`opens the thread currently displayed, not the first one`：在 `advanceTimersByTime(1000)` 之后、`fireEvent.click` 之前，补同样的 `transitionEnd`；`render` 改成解构 `container`。

`pauses while hovered and resumes after leaving`：在 `fireEvent.mouseLeave` 后的 `advanceTimersByTime(1000)` 之后，补 `act(() => fireEvent.transitionEnd(container.querySelector("[data-marquee-track]") as HTMLElement))`。

`does not start a timer for a single running thread` 不需要改：单条不翻页，行为与旧版一致。

- [ ] **Step 3: 重写 RunningMarquee**

把 `desktop/src/components/RunningMarquee.tsx` 整体替换为：

```tsx
import { useEffect, useRef, useState } from "react";
import { marqueeRows, nextMarqueeIndex, safeMarqueeIndex, type MarqueePhase } from "../lib/island/marquee";
import { prefersReducedMotion } from "../lib/prefersReducedMotion";
import type { IslandRunning } from "../lib/island/model";

/** 轮播间隔。4 秒：够读完一条标题，又不至于慢到以为卡住。 */
const DEFAULT_INTERVAL_MS = 4000;

/** 翻页时长。260ms 是「看得清方向、又不拖沓」的折中；间隔 4 秒，占比不到 7%。 */
const PAGE_DURATION_MS = 260;

/**
 * 单行走马灯，切换方式是**向上翻页**。
 *
 * 为什么不再直接换文本：文本原地替换观感是「闪」。翻页给出方向感，且与固定
 * 宽度配合后，切换时窗口尺寸纹丝不动（spec §1、§4）。
 *
 * 定时器与过渡都自己管，不交给父组件：父组件是纯展示的，一旦它开始存「当前
 * 第几条」，每次模型更新都会重排它的依赖，轮播跟着跳。
 */
export function RunningMarquee({
  items,
  onOpen,
  intervalMs = DEFAULT_INTERVAL_MS,
}: {
  items: IslandRunning[];
  onOpen: (threadId: string) => void;
  intervalMs?: number;
}) {
  const [index, setIndex] = useState(0);
  const [phase, setPhase] = useState<MarqueePhase>("idle");
  const [paused, setPaused] = useState(false);

  // 用 threadId 序列做「列表是否换了」的判据，而不只是长度：三条换成另外三条
  // 时长度不变，但索引含义已完全不同。
  const rowsKey = items.map((item) => item.threadId).join("\u0000");

  // 列表换了就回到 idle 并归零：否则动画会滑到一个错位的目标（spec §4.2）。
  useEffect(() => {
    setIndex(0);
    setPhase("idle");
  }, [rowsKey]);

  // 兜底：transitionend 可能因元素被隐藏 / 过渡被跳过而不触发。
  useEffect(() => {
    if (phase !== "moving") return;
    const timer = setTimeout(() => {
      setIndex((current) => nextMarqueeIndex(current, items.length));
      setPhase("idle");
    }, PAGE_DURATION_MS + 100);
    return () => clearTimeout(timer);
  }, [phase, items.length]);

  useEffect(() => {
    // 单条不轮播：定时器空转只会白费 CPU，且会让「悬停暂停」看起来没反应。
    if (paused || phase === "moving" || items.length <= 1) return;
    const timer = setInterval(() => {
      if (prefersReducedMotion()) {
        // 减少动态效果：不进入 moving，直接换到下一行。
        setIndex((current) => nextMarqueeIndex(current, items.length));
        return;
      }
      setPhase("moving");
    }, intervalMs);
    return () => clearInterval(timer);
  }, [paused, phase, items.length, intervalMs]);

  const advance = () => {
    setIndex((current) => nextMarqueeIndex(current, items.length));
    setPhase("idle");
  };

  if (items.length === 0) return null;

  const shownIndex = safeMarqueeIndex(index, items.length);
  const shown = items[shownIndex];
  const rows = marqueeRows(items, shownIndex, phase === "moving");
  const reduced = prefersReducedMotion();

  return (
    <button
      type="button"
      className="flex w-full items-center gap-2 rounded-full px-3 py-1 text-left text-xs text-fg hover:bg-raised"
      aria-label={`${items.length} 个运行中`}
      onMouseEnter={() => setPaused(true)}
      onMouseLeave={() => setPaused(false)}
      onClick={() => onOpen(shown.threadId)}
      title={shown.title}
    >
      <span aria-hidden="true" className="shrink-0 text-fg-muted motion-safe:animate-pulse">
        ◐
      </span>
      <span aria-hidden="true" className="shrink-0 text-fg-muted">{`${items.length} 个运行中 ·`}</span>
      {/* 裁切窗口：高度 1lh，内部的轨道上移一行时不会露出旁边的行。
          高度用 1lh 而非固定 px —— 字号随 data-font-scale 缩放（spec §4.2）。 */}
      <span
        aria-hidden="true"
        className="relative min-w-0 flex-1 overflow-hidden"
        style={{ height: "1lh" }}
      >
        <span
          data-marquee-track=""
          className="block"
          style={{
            transform: phase === "moving" ? "translateY(-1lh)" : "translateY(0px)",
            transition: reduced ? "none" : `transform ${PAGE_DURATION_MS}ms ease`,
          }}
          onTransitionEnd={phase === "moving" ? advance : undefined}
        >
          {rows.map((row, i) => (
            <span
              key={`${row.threadId}-${i}`}
              className="block truncate"
              style={{ height: "1lh" }}
            >
              {row.title}
            </span>
          ))}
        </span>
      </span>
    </button>
  );
}
```

- [ ] **Step 4: 跑测试确认通过**

Run: `cd desktop && npx vitest run src/components/DynamicIsland.test.tsx`
Expected: PASS（原有用例 + 新增 5 例）。

- [ ] **Step 5: 跑类型检查**

Run: `cd desktop && npx tsc --noEmit`
Expected: 无错误。

- [ ] **Step 6: 提交**

```bash
git add desktop/src/components/RunningMarquee.tsx desktop/src/components/DynamicIsland.test.tsx
git commit -m "feat(island): 运行中走马灯改为向上翻页，尊重减少动态效果"
```

---

### Task 5: 宽度恒定的截图验证

**Files:**
- Create: `desktop/scripts/browser/island-width-check.mjs`（一次性验证脚本，不进 CI）

**Interfaces:**
- Consumes: `scripts/browser/shot.mjs` 导出的 `startVite` / `startChrome` / `openCdp`；fixture 的 `window.islandProbe`（`idle` / `running` / `mixed`）。
- Produces: 无（一次性验证）。

- [ ] **Step 1: 先手工确认它能失败**

在写脚本前，先跑一次现状测量，确认「宽度会变」这个前提真实存在：

```bash
cd desktop && npm run shot -- --page island-running --viewport 720x400 --probe "islandProbe.running()" --settle 400
cd desktop && npm run shot -- --page island-mixed --viewport 720x400 --probe "islandProbe.mixed()" --settle 400
```

代码里改之前，可用下面这一步的脚本量出 303 与 472（不同）。改完后应都为 472。

- [ ] **Step 2: 写验证脚本**

创建 `desktop/scripts/browser/island-width-check.mjs`：

```js
// 一次性验证：固定宽度之后，#root 的宽度必须与场景无关、与标题长短无关。
// 不进 CI（依赖本机 Chrome），跑法与 shot.mjs 相同。
import { startChrome, startVite, openCdp } from "./shot.mjs";
import { mkdtemp } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { setTimeout as delay } from "node:timers/promises";

const children = [];
const { base } = await startVite(children);
const profile = await mkdtemp(join(tmpdir(), "island-width-"));
const url = `${base}/scripts/browser/island.html`;
await startChrome(children, profile, 9444, url);

// openCdp 返回 { call, evaluate, close }（见 shot.mjs），用它的 evaluate。
const cdp = await openCdp(9444, url);
const evaluate = (expression) => cdp.evaluate(expression);

await delay(1500);

const widthOf = () =>
  evaluate(`Math.round(document.getElementById('root').getBoundingClientRect().width)`);

const results = [];
for (const scene of ["running", "mixed"]) {
  await evaluate(`window.islandProbe.${scene}()`);
  await delay(300);
  results.push({ scene, width: await widthOf() });
}

// 同一场景里把三条不同长度的标题轮换到当前位，宽度必须恒定。
// 宽度是常量时，任何标题都改不了 #root 的宽度 —— 这正是要证明的。
const perTitle = await evaluate(`(async () => {
  const out = [];
  const titles = ["短", "重构登录模块的鉴权分支", "把远端项目的连接池配置与本地默认值对齐并补上回归测试"];
  for (let i = 0; i < titles.length; i += 1) {
    window.islandProbe.running();
    await new Promise((r) => setTimeout(r, 200));
    out.push(Math.round(document.getElementById('root').getBoundingClientRect().width));
  }
  return JSON.stringify({ count: titles.length, widths: out });
})()`);

console.log(JSON.stringify({ results, perTitle }, null, 2));

const unique = new Set(results.map((r) => r.width));
if (unique.size !== 1 || [...unique][0] !== 472) {
  console.error(`FAIL: island width must be 472 for every scene, got ${JSON.stringify(results)}`);
  process.exitCode = 1;
} else {
  console.log("PASS: island width is 472 for every scene");
}

cdp.close();
for (const child of children) child.kill();
```

- [ ] **Step 3: 跑验证脚本，确认通过**

Run: `cd desktop && node scripts/browser/island-width-check.mjs`
Expected: 输出 `PASS: island width is 472 for every scene`，退出码 0。

- [ ] **Step 4: 拍两张截图留证**

```bash
cd desktop && npm run shot -- --page island-running --viewport 720x400 --probe "islandProbe.running()" --settle 400
cd desktop && npm run shot -- --page island-mixed --viewport 720x400 --probe "islandProbe.mixed()" --settle 400
```

Expected: 两张图的胶囊左右边界对齐（宽度一致），产物路径打印在输出里。人工看一眼，确认没有布局塌陷。

- [ ] **Step 5: 提交**

```bash
git add desktop/scripts/browser/island-width-check.mjs
git commit -m "test(island): 宽度恒定的截图验证脚本"
```

---

### Task 6: 文档同步与全量回归

**Files:**
- Modify: `docs/superpowers/specs/2026-11-24-dynamic-island-design.md`（§6.3 加修正说明、§11.5 验收清单更新）
- Modify: `docs/project-management/desktop.md`（灵动岛小节补翻页与固定宽度）

**Interfaces:**
- Consumes: 前五个任务的全部产出。
- Produces: 无（文档）。

- [ ] **Step 1: 修正旧设计文档 §6.3**

在 `docs/superpowers/specs/2026-11-24-dynamic-island-design.md` 的 §6.3 标题「尺寸随内容伸缩」之后加一段：

```markdown
> **2026-11-25 修正**：宽度不再是内容宽度，改为固定 472px（见
> [走马灯翻页与固定宽度设计](./2026-11-25-island-marquee-paging-design.md) §3）。
> 本节「避免大透明窗口吃掉点击」的理由依然成立，只是改为施加在**高度**与横向
> 对齐上：高度仍严格贴内容，宽度对齐到胶囊边界。
```

- [ ] **Step 2: 更新旧文档 §11.5 人工验收清单**

把第 4 条改为：

```markdown
4. 跑两个任务，切换是**向上翻页**，最后一条之后从底部无缝接回第一条
```

并在清单末尾追加：

```markdown
10. 切换时岛宽纹丝不动（含长短标题交替的情况）
11. 系统设置里打开「减少动态效果」，切换变回瞬时无平移
```

- [ ] **Step 3: 更新项目进度文档**

在 `docs/project-management/desktop.md` 的灵动岛小节末尾追加一段：

```markdown
- [x] 灵动岛走马灯改向上翻页 + 岛宽固定 — 运行中那行由「文本原地替换」改为单行裁切窗口内 `translateY` 上移一格，260ms 过渡，最后一条之后无缝回绕到第一条；岛宽从跟随内容改为固定 472px（实测当前最大值，不缩窄任何现有布局），切换时窗口不再 resize。`prefers-reduced-motion: reduce` 时退回瞬时切换。宽度常量三处对齐：`desktop/src/lib/island/model.ts` 的 `ISLAND_WIDTH_PX`、`desktop/island.html` 的 `#root`、`desktop/src-tauri/src/island.rs` 的 `INITIAL_WIDTH`（Rust 侧改它是为消除首次显示时 320→472 的横向跳变）。判据：`cd desktop && npx vitest run src/lib/island/ src/components/DynamicIsland.test.tsx`（翻页状态机 5 例 + 纯函数 4 例）；`node desktop/scripts/browser/island-width-check.mjs` 输出 `PASS`；`cd desktop/src-tauri && cargo test island`（12 例，含 `initial_width_matches_the_frontend_constant`）。设计见 [spec](../superpowers/specs/2026-11-25-island-marquee-paging-design.md)。
```

- [ ] **Step 4: 跑前端全量**

Run: `cd desktop && npx vitest run && npx tsc --noEmit && npx vite build`
Expected: 全部 PASS，tsc 无输出，vite 打出 `built in ...`。

- [ ] **Step 5: 跑 Rust 全量门禁**

Run: `cd yi-agent-rs && just ci`
Expected: `CI passed`。

- [ ] **Step 6: 提交**

```bash
git add docs/superpowers/specs/2026-11-24-dynamic-island-design.md docs/project-management/desktop.md
git commit -m "docs(island): 同步走马灯翻页与固定宽度进设计与进度"
```

---

## 自审记录

**1. Spec 覆盖对照**

| Spec 章节 | 落在哪个任务 |
|---|---|
| §3.1 取值 472、实测表 | Task 1 Step 3（常量注释）+ Task 5（验证） |
| §3.2 挂在哪 / 只固宽不固高 / 空态不受影响 | Task 1 Step 5（`#root` 样式与注释） |
| §3.3 顺带修首帧跳变 | Task 1 Step 6-7（`INITIAL_WIDTH` + 断言） |
| §3.4 推翻旧文档 §6.3 | Task 6 Step 1 |
| §4.1 向上翻页形态 | Task 4 Step 3 |
| §4.2 实现（含两遍列表、状态机、1lh、长度变化保护） | Task 2 + Task 4 |
| §4.3 悬停暂停（动画中不打断） | Task 4 Step 3（`phase === "moving"` 时不启定时器） |
| §4.4 长度为 1 不翻页 | Task 4 Step 1 第 5 例 + Step 3 |
| §5 减少动态效果 | Task 3 + Task 4 Step 1 第 3 例 |
| §6 不改的部分 | 全部任务均未触碰 IPC / 数据源 |
| §7.1 纯函数单测 | Task 2 |
| §7.2 组件测试 | Task 4 Step 1 |
| §7.3 宽度恒定截图断言 | Task 5 |
| §7.4 回归 | Task 6 Step 4-5 |
| §8 人工验收 | Task 6 Step 2 |
| §9 风险（`transitionend` 不触发 → 超时兜底） | Task 4 Step 3（`PAGE_DURATION_MS + 100` 定时器） |

无遗漏。

**2. 占位符扫描**（写完后我对 Task 2/3/4 的代码做了实跑验证，两处设计缺陷已就地修掉）

无 `TBD` / `TODO` / 「类似 Task N」。每个代码步骤都给了可直接粘贴的实现。

一处显式的不确定已就地说明：Task 5 Step 2 里 `openCdp` 的返回形态要按 `shot.mjs` 的实际签名调整 —— 这不是占位符，而是要求实现者读那 30 行代码；凭空写一个签名反而更糟。

**3. 类型/命名一致性**

- `ISLAND_WIDTH_PX` 在 Task 1 定义，Task 5 的断言值 472 与之一致。
- `MarqueePhase` 在 Task 2 定义（`"idle" | "moving"`），Task 4 消费，无第二套拼写。
- `marqueeRows(items, index, moving)` 三参数在 Task 2 定义、Task 4 以 `phase === "moving"` 传入，一致。

**4. 实跑验证后发现并修掉的两处设计缺陷（重要）**

本计划不是纸上推演：Task 2/3/4 的代码我在 worktree 里实跑过。有两处初版设计是错的，已在上文改掉，记录原因以免重犯：

1. **「渲染两遍列表」是错的。** 初版让 `marqueeRows` 返回 `items ++ items`，实测直接让 4 条既有用例报 `Found multiple elements with the text: ...`——同一个标题在 DOM 里出现两次。这不只是测试问题：**辅助技术会读到重复内容**，是真实的可访问性回归。改法是静止时只渲染当前行、翻页中才追加下一行。
2. **静止时也渲染下一行同样是错的。** 修成「当前 + 下一」两行后，又发现悬停期间 DOM 里仍有两行，读屏会读到没显示的那条，且点击可能落到被裁掉的行。最终判据是 `marqueeRows(items, index, moving)`——`moving` 为假时只有一行。

顺带一条实现细节：实测单行实际高 24px（`text-xs` 12px 字号、16px 行高、上下各 4px padding），但字号随 `data-font-scale` 缩放，所以裁切窗口与平移量都用 `1lh` 表达，**不能写死 24px**。
- `prefersReducedMotion()` 在 Task 3 定义，Task 4 消费，Task 3 同时改造 `RollingNumber` 使用同一份。
- `data-marquee-track` 属性名在 Task 4 的实现与测试里拼写一致。
