# 对话时间线刻度轨道就近吸附与波浪交互 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 消除 `TurnMilestoneRail` 刻度轨道线间与边缘点击死区，按鼠标到上下刻度线的连续距离实现就近吸附点击、波浪渐进宽度/高亮动效以及右侧浮层列表同步联动。

**Architecture:** 将距离归属与波浪权重计算拆分为纯函数模块 `desktop/src/lib/railProximity.ts`，再由 `desktop/src/components/TurnMilestoneRail.tsx` 在无间隙刻度槽容器上捕获相对指针 Y 坐标，驱动左侧每根刻度的实时宽度/色彩与右侧浮层的预选高亮及可视区滚动。

**Tech Stack:** React 19, TypeScript 6, Tailwind CSS 4, Vitest 3, @testing-library/react (jsdom)

## Global Constraints

- 依据设计文档：`docs/superpowers/specs/2026-12-29-timeline-proximity-interaction-design.md`。
- 不改变 `MIN_RAIL_SLACK_PX = 48`、`MAX_RAIL_TICKS = 32` 以及 `findActiveMilestoneId` 的滚动活跃轮次判定逻辑。
- 浮层自动滚动只允许写入 `listRef.current.scrollTop`，绝不写入主对话 `scrollerRef.current.scrollTop`。
- 保留每个刻度 `<button>` 的语义、`aria-label`、`aria-current` 与键盘 `Tab` / `Enter` / `Escape` 操作。
- 尊重 `prefers-reduced-motion: reduce`：减弱动态模式下关闭过渡动画与邻居波浪放大，仅保留最近刻度的明确高亮与零死区点击。
- Commit message 遵循 conventional commits（首行 <= 72 字符），不要写 `Co-Authored-By: Claude ...`。

---

### Task 1: 距离归属与波浪权重纯函数模块

**Files:**
- Create: `desktop/src/lib/railProximity.ts`
- Test: `desktop/src/lib/railProximity.test.ts`

**Interfaces:**
- Consumes: 无外部业务依赖。
- Produces:
  - `export const RAIL_TICK_STRIDE_PX = 16;`
  - `export const RAIL_WAVE_RADIUS_TICKS = 2.2;`
  - `export const RAIL_BASE_WIDTH_PX = 10;`
  - `export const RAIL_LATEST_WIDTH_PX = 14;`
  - `export const RAIL_ACTIVE_WIDTH_PX = 16;`
  - `export const RAIL_MAX_WIDTH_PX = 22;`
  - `export interface TickWidthOptions { isActive: boolean; isLatest: boolean; waveWeight: number; isNearest: boolean; reducedMotion?: boolean; }`
  - `export function findNearestTickIndex(pointerY: number, tickCount: number, stridePx?: number): number | null`
  - `export function computeTickWaveWeight(pointerY: number, tickIndex: number, stridePx?: number, radiusTicks?: number): number`
  - `export function computeTickWidthPx(options: TickWidthOptions): number`

- [ ] **Step 1: Write the failing unit tests**

创建 `desktop/src/lib/railProximity.test.ts`：

```ts
import { describe, expect, it } from "vitest";
import {
  RAIL_ACTIVE_WIDTH_PX,
  RAIL_BASE_WIDTH_PX,
  RAIL_LATEST_WIDTH_PX,
  RAIL_MAX_WIDTH_PX,
  RAIL_TICK_STRIDE_PX,
  RAIL_WAVE_RADIUS_TICKS,
  computeTickWaveWeight,
  computeTickWidthPx,
  findNearestTickIndex,
} from "./railProximity";

describe("findNearestTickIndex", () => {
  it("returns null for empty tick lists or non-finite pointerY", () => {
    expect(findNearestTickIndex(10, 0)).toBeNull();
    expect(findNearestTickIndex(10, -3)).toBeNull();
    expect(findNearestTickIndex(Number.NaN, 5)).toBeNull();
    expect(findNearestTickIndex(Number.POSITIVE_INFINITY, 5)).toBeNull();
  });

  it("always returns 0 when there is only one tick", () => {
    expect(findNearestTickIndex(-20, 1)).toBe(0);
    expect(findNearestTickIndex(8, 1)).toBe(0);
    expect(findNearestTickIndex(100, 1)).toBe(0);
  });

  it("picks the closer tick when pointer sits between two lines, preferring the upper tick on exact midpoint", () => {
    // 步长 16px：第 0 根中心 8px，第 1 根中心 24px，精确中点 16px
    expect(findNearestTickIndex(15.9, 4, RAIL_TICK_STRIDE_PX)).toBe(0);
    expect(findNearestTickIndex(16, 4, RAIL_TICK_STRIDE_PX)).toBe(0);
    expect(findNearestTickIndex(16.1, 4, RAIL_TICK_STRIDE_PX)).toBe(1);
    expect(findNearestTickIndex(31.9, 4, RAIL_TICK_STRIDE_PX)).toBe(1);
    expect(findNearestTickIndex(32.1, 4, RAIL_TICK_STRIDE_PX)).toBe(2);
  });

  it("clamps pointer positions above the top padding or below the bottom padding", () => {
    expect(findNearestTickIndex(-12, 5)).toBe(0);
    expect(findNearestTickIndex(0, 5)).toBe(0);
    expect(findNearestTickIndex(500, 5)).toBe(4);
  });
});

describe("computeTickWaveWeight", () => {
  it("returns 1 at tick center, decays monotonically with distance, and drops to 0 outside radius", () => {
    const center1 = 1.5 * RAIL_TICK_STRIDE_PX; // 24px
    expect(computeTickWaveWeight(center1, 1)).toBeCloseTo(1, 5);

    const wNear = computeTickWaveWeight(center1 + 4, 1);
    const wMid = computeTickWaveWeight(center1 + 12, 1);
    const wFar = computeTickWaveWeight(center1 + 24, 1);
    expect(wNear).toBeGreaterThan(wMid);
    expect(wMid).toBeGreaterThan(wFar);
    expect(wFar).toBeGreaterThan(0);

    const boundaryDist = RAIL_WAVE_RADIUS_TICKS * RAIL_TICK_STRIDE_PX;
    expect(computeTickWaveWeight(center1 + boundaryDist, 1)).toBe(0);
    expect(computeTickWaveWeight(center1 + boundaryDist + 10, 1)).toBe(0);
    expect(computeTickWaveWeight(Number.NaN, 1)).toBe(0);
  });
});

describe("computeTickWidthPx", () => {
  it("returns base widths when waveWeight is 0 and not nearest", () => {
    expect(
      computeTickWidthPx({ isActive: false, isLatest: false, waveWeight: 0, isNearest: false }),
    ).toBe(RAIL_BASE_WIDTH_PX);
    expect(
      computeTickWidthPx({ isActive: false, isLatest: true, waveWeight: 0, isNearest: false }),
    ).toBe(RAIL_LATEST_WIDTH_PX);
    expect(
      computeTickWidthPx({ isActive: true, isLatest: false, waveWeight: 0, isNearest: false }),
    ).toBe(RAIL_ACTIVE_WIDTH_PX);
  });

  it("reaches max width when nearest or waveWeight is 1, and never shrinks below base width", () => {
    expect(
      computeTickWidthPx({ isActive: false, isLatest: false, waveWeight: 1, isNearest: true }),
    ).toBe(RAIL_MAX_WIDTH_PX);
    expect(
      computeTickWidthPx({ isActive: false, isLatest: false, waveWeight: 0, isNearest: true }),
    ).toBe(RAIL_MAX_WIDTH_PX);
    expect(
      computeTickWidthPx({ isActive: true, isLatest: false, waveWeight: 0.1, isNearest: false }),
    ).toBe(RAIL_ACTIVE_WIDTH_PX);
  });

  it("ignores neighbor wave amplification when reducedMotion is true while preserving nearest expansion", () => {
    expect(
      computeTickWidthPx({
        isActive: false,
        isLatest: false,
        waveWeight: 0.8,
        isNearest: false,
        reducedMotion: true,
      }),
    ).toBe(RAIL_BASE_WIDTH_PX);
    expect(
      computeTickWidthPx({
        isActive: false,
        isLatest: false,
        waveWeight: 0.8,
        isNearest: true,
        reducedMotion: true,
      }),
    ).toBe(RAIL_MAX_WIDTH_PX);
  });
});
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/lib/railProximity.test.ts`
Expected: FAIL with module `./railProximity` not found.

- [ ] **Step 3: Implement `desktop/src/lib/railProximity.ts`**

创建 `desktop/src/lib/railProximity.ts`：

```ts
export const RAIL_TICK_STRIDE_PX = 16;
export const RAIL_WAVE_RADIUS_TICKS = 2.2;
export const RAIL_BASE_WIDTH_PX = 10;
export const RAIL_LATEST_WIDTH_PX = 14;
export const RAIL_ACTIVE_WIDTH_PX = 16;
export const RAIL_MAX_WIDTH_PX = 22;

export interface TickWidthOptions {
  isActive: boolean;
  isLatest: boolean;
  waveWeight: number;
  isNearest: boolean;
  reducedMotion?: boolean;
}

/**
 * 根据鼠标相对刻度列表顶部的纵向坐标 `pointerY`，找出距离中心最近的一根刻度下标。
 * - 每根刻度槽高 `stridePx`，第 `i` 根中心位于 `(i + 0.5) * stridePx`。
 * - 精确落在两根线中点（与上下中心等距）时，严格 `<` 比较保证稳定归属偏上的刻度。
 * - 落在首/尾刻度外侧（如轨道上下内边距）时自动归属首/尾刻度。
 */
export function findNearestTickIndex(
  pointerY: number,
  tickCount: number,
  stridePx = RAIL_TICK_STRIDE_PX,
): number | null {
  if (tickCount <= 0 || !Number.isFinite(pointerY) || stridePx <= 0) {
    return null;
  }
  let bestIndex = 0;
  let bestDist = Math.abs(pointerY - 0.5 * stridePx);
  for (let i = 1; i < tickCount; i += 1) {
    const center = (i + 0.5) * stridePx;
    const dist = Math.abs(pointerY - center);
    if (dist < bestDist) {
      bestDist = dist;
      bestIndex = i;
    }
  }
  return bestIndex;
}

/**
 * 计算单根刻度的平滑余弦衰减权重（范围 [0, 1]）。
 * 中心处为 1，距离达到或超过 `radiusTicks` 格步长时平滑归 0。
 */
export function computeTickWaveWeight(
  pointerY: number,
  tickIndex: number,
  stridePx = RAIL_TICK_STRIDE_PX,
  radiusTicks = RAIL_WAVE_RADIUS_TICKS,
): number {
  if (!Number.isFinite(pointerY) || stridePx <= 0 || radiusTicks <= 0) {
    return 0;
  }
  const center = (tickIndex + 0.5) * stridePx;
  const distTicks = Math.abs(pointerY - center) / stridePx;
  if (distTicks >= radiusTicks) {
    return 0;
  }
  return 0.5 * (1 + Math.cos((Math.PI * distTicks) / radiusTicks));
}

/**
 * 将波浪权重与当前状态映射为刻度线渲染宽度（px）。
 */
export function computeTickWidthPx({
  isActive,
  isLatest,
  waveWeight,
  isNearest,
  reducedMotion = false,
}: TickWidthOptions): number {
  const baseWidth = isActive
    ? RAIL_ACTIVE_WIDTH_PX
    : isLatest
      ? RAIL_LATEST_WIDTH_PX
      : RAIL_BASE_WIDTH_PX;

  if (isNearest) {
    return RAIL_MAX_WIDTH_PX;
  }
  if (reducedMotion || waveWeight <= 0) {
    return baseWidth;
  }
  const clamped = Math.min(1, Math.max(0, waveWeight));
  const waveWidth = RAIL_BASE_WIDTH_PX + clamped * (RAIL_MAX_WIDTH_PX - RAIL_BASE_WIDTH_PX);
  return Math.round(Math.max(baseWidth, waveWidth) * 2) / 2;
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cd desktop && npx vitest run src/lib/railProximity.test.ts`
Expected: PASS (all tests in `railProximity.test.ts` pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/railProximity.ts desktop/src/lib/railProximity.test.ts
git commit -m "feat(desktop): add timeline rail proximity and wave weight helpers"
```

---

### Task 2: `TurnMilestoneRail` 零死区命中、连续波浪动效与减弱动态适配

**Files:**
- Modify: `desktop/src/components/TurnMilestoneRail.tsx`
- Test: `desktop/src/components/TurnMilestoneRail.test.tsx`

**Interfaces:**
- Consumes: `desktop/src/lib/railProximity.ts` 中的 `RAIL_TICK_STRIDE_PX`、`computeTickWaveWeight`、`computeTickWidthPx`、`findNearestTickIndex`。
- Produces:
  - `TurnMilestoneRail` 轨道容器属性：`data-turn-milestone-track=""`（外层胶囊）与 `data-turn-milestone-ticks=""`（内层无间隙刻度列表）。
  - 刻度按钮状态属性：当前被就近选中或键盘聚焦的刻度附加 `data-turn-milestone-nearest="true"`，内部线条 `<span>` 使用 `style={{ width: `${widthPx}px` }}`。
  - 组件内部状态：`pointerY: number | null`、`focusedTickIndex: number | null`、`nearestTickIndex: number | null`（供 Task 3 派生 `previewedMilestoneId`）。

- [ ] **Step 1: Write the failing component tests for proximity hover, wave widths, gap/edge clicks, and reduced motion**

在 `desktop/src/components/TurnMilestoneRail.test.tsx` 的 `describe("TurnMilestoneRail", ...)` 末尾添加如下测试（并补充 `stubTicksRect` 辅助函数）：

```tsx
/** 为 `[data-turn-milestone-ticks]` 挂载固定步长几何，方便测指针 Y 坐标就近吸附。 */
function stubTicksRect(container: HTMLElement, top = 100, tickCount = 5): HTMLElement {
  const ticks = container.querySelector<HTMLElement>("[data-turn-milestone-ticks]")!;
  ticks.getBoundingClientRect = () => domRect(top, 20, tickCount * 16, 24);
  return ticks;
}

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
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx`
Expected: FAIL (cannot find `[data-turn-milestone-track]` / `[data-turn-milestone-ticks]`).

- [ ] **Step 3: Implement zero-deadzone track, wave sizing, and reduced motion in `TurnMilestoneRail.tsx`**

修改 `desktop/src/components/TurnMilestoneRail.tsx`：
1. 引入 `MouseEvent`（来自 `"react"`）以及 `railProximity.ts` 的 `RAIL_TICK_STRIDE_PX`、`computeTickWaveWeight`、`computeTickWidthPx`、`findNearestTickIndex`。
2. 添加轻量 hook `usePrefersReducedMotion()`：
   ```ts
   function usePrefersReducedMotion(): boolean {
     const [reduced, setReduced] = useState<boolean>(() =>
       typeof window !== "undefined" && typeof window.matchMedia === "function"
         ? window.matchMedia("(prefers-reduced-motion: reduce)").matches
         : false,
     );
     useEffect(() => {
       if (typeof window === "undefined" || typeof window.matchMedia !== "function") return;
       const mq = window.matchMedia("(prefers-reduced-motion: reduce)");
       setReduced(mq.matches);
       const onChange = (e: MediaQueryListEvent) => setReduced(e.matches);
       mq.addEventListener?.("change", onChange);
       return () => mq.removeEventListener?.("change", onChange);
     }, []);
     return reduced;
   }
   ```
3. 在 `TurnMilestoneRail` 内新增：
   - `const ticksRef = useRef<HTMLDivElement | null>(null);`
   - `const [pointerY, setPointerY] = useState<number | null>(null);`
   - `const [focusedTickIndex, setFocusedTickIndex] = useState<number | null>(null);`
   - `const reducedMotion = usePrefersReducedMotion();`
   - 辅助函数 `resolveStridePx(ticksEl: HTMLDivElement | null, tickCount: number)`：当 `ticksEl` 存在且 `rect.height > 0 && tickCount > 0` 时返回 `rect.height / tickCount`，否则回退 `RAIL_TICK_STRIDE_PX`。
   - `const resolvePointerY = useCallback((clientY: number): number | null => { const ticksEl = ticksRef.current; if (ticksEl === null) return null; return clientY - ticksEl.getBoundingClientRect().top; }, []);`
   - `handleTrackMouseMove(e: MouseEvent<HTMLDivElement>)`：读取 `resolvePointerY(e.clientY)` 更新 `pointerY`，同时把 `focusedTickIndex` 置 `null`。
   - `handleTrackMouseLeave()`：把 `pointerY` 置 `null`。
   - `handleTrackClick(e: MouseEvent<HTMLDivElement>)`：仅当点击直接落在轨道容器（或任意未被按钮拦截的区域）时，计算 `y = resolvePointerY(e.clientY)` 与 `stride = resolveStridePx(ticksRef.current, sampledIndices.length)`，通过 `findNearestTickIndex(y, sampledIndices.length, stride)` 找到对应 `milestone` 并调用 `handleSelect(milestone)`。
   - 派生 `stridePx`（来自 `ticksRef.current` 或 `RAIL_TICK_STRIDE_PX`）与 `nearestTickIndex`：
     - `pointerY !== null` 时取 `findNearestTickIndex(pointerY, sampledIndices.length, stridePx)`；
     - 否则若 `focusedTickIndex !== null && focusedTickIndex < sampledIndices.length` 取 `focusedTickIndex`；
     - 否则 `null`。
   - 在 `handleSelect`、`handleBlur`、`handleKeyDown (Escape)`、关闭定时器和会话切换 `useEffect` 中重置 `setPointerY(null)` 与 `setFocusedTickIndex(null)`。
4. 更新轨道 JSX：
   ```tsx
   <div
     data-turn-milestone-track=""
     onMouseMove={handleTrackMouseMove}
     onMouseLeave={handleTrackMouseLeave}
     onClick={handleTrackClick}
     className="cursor-pointer rounded-full px-1.5 py-2 transition-colors hover:bg-raised/60"
   >
     <div
       ref={ticksRef}
       data-turn-milestone-ticks=""
       className="flex w-6 flex-col items-start"
     >
       {sampledIndices.map((idx, tickPos) => {
         const m = milestones[idx];
         const isActive = m.id === activeId;
         const isNearest = nearestTickIndex === tickPos;
         const waveWeight =
           pointerY !== null
             ? computeTickWaveWeight(pointerY, tickPos, stridePx)
             : 0;
         const widthPx = computeTickWidthPx({
           isActive,
           isLatest: m.isLatest,
           waveWeight,
           isNearest,
           reducedMotion,
         });
         const previewText = m.preview || t("chat.milestones.attachmentFallback");
         const colorClass = isNearest
           ? m.isLatest
             ? "bg-blue-500"
             : "bg-fg"
           : !reducedMotion && waveWeight >= 0.25
             ? isActive
               ? "bg-fg"
               : m.isLatest
                 ? "bg-blue-500/90"
                 : "bg-fg-muted"
             : isActive
               ? "bg-fg"
               : m.isLatest
                 ? "bg-blue-500/80"
                 : "bg-fg-faint/55";
         const transitionClass =
           pointerY !== null
             ? "transition-colors duration-100 motion-reduce:transition-none"
             : "transition-[width,background-color] duration-150 ease-out motion-reduce:transition-none";
         return (
           <button
             key={m.id}
             type="button"
             data-turn-milestone-tick={m.id}
             data-turn-milestone-nearest={isNearest ? "true" : undefined}
             aria-label={t("chat.milestones.itemAria", {
               ordinal: m.ordinal,
               preview: previewText,
             })}
             aria-current={isActive ? "location" : undefined}
             onFocus={() => setFocusedTickIndex(tickPos)}
             onClick={(e) => {
               e.stopPropagation();
               handleSelect(m);
             }}
             className="flex h-4 w-full items-center focus:outline-none"
           >
             <span
               aria-hidden="true"
               style={{ width: `${widthPx}px` }}
               className={["block h-0.5 rounded-full", colorClass, transitionClass].join(" ")}
             />
           </button>
         );
       })}
     </div>
   </div>
   ```

- [ ] **Step 4: Run tests to verify all pass**

Run: `cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx`
Expected: PASS (all existing and newly added tests pass).

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/TurnMilestoneRail.tsx desktop/src/components/TurnMilestoneRail.test.tsx
git commit -m "feat(desktop): add zero-deadzone proximity hit and wave motion to timeline rail"
```

---

### Task 3: 右侧浮层同步预选高亮、滚入视野与移入释放控制权

**Files:**
- Modify: `desktop/src/components/TurnMilestoneRail.tsx`
- Test: `desktop/src/components/TurnMilestoneRail.test.tsx`

**Interfaces:**
- Consumes: Task 2 在 `TurnMilestoneRail` 内维护的 `nearestTickIndex`、`pointerY`、`focusedTickIndex`。
- Produces:
  - 浮层项属性：`data-turn-milestone-previewed="true"`（当且仅当该项与左侧当前吸附/键盘聚焦的刻度匹配时存在）。
  - 浮层容器 `[data-turn-milestone-popover]` 监听 `onMouseEnter`，清空左侧预选态。
  - `useLayoutEffect` 优先滚入 `previewedMilestoneId`，其次 `activeId ?? latest?.id`。

- [ ] **Step 1: Write the failing tests for popover sync highlight, auto-scroll, pointer handoff, and keyboard focus sync**

在 `desktop/src/components/TurnMilestoneRail.test.tsx` 的 `describe("TurnMilestoneRail", ...)` 末尾添加：

```tsx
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
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cd desktop && npx vitest run src/components/TurnMilestoneRail.test.tsx`
Expected: FAIL (`data-turn-milestone-previewed` is null).

- [ ] **Step 3: Implement popover preview sync and pointer handoff in `TurnMilestoneRail.tsx`**

修改 `desktop/src/components/TurnMilestoneRail.tsx`：
1. 派生 `previewedMilestoneId`：
   ```ts
   const previewedMilestoneId =
     nearestTickIndex !== null && sampledIndices[nearestTickIndex] !== undefined
       ? (milestones[sampledIndices[nearestTickIndex]]?.id ?? null)
       : null;
   ```
2. 更新浮层自动滚动 `useLayoutEffect`：
   - 把 `const targetId = activeId ?? latest?.id;` 改为：
     `const targetId = previewedMilestoneId ?? activeId ?? latest?.id;`
   - 依赖数组改为 `[open, previewedMilestoneId, activeId, milestones]`。
3. 在 `[data-turn-milestone-popover]` 上添加：
   ```tsx
   onMouseEnter={() => {
     setPointerY(null);
     setFocusedTickIndex(null);
   }}
   ```
4. 在浮层列表项 `<button data-turn-milestone-item={m.id}>` 上：
   - 添加 `const isPreviewed = m.id === previewedMilestoneId;`
   - 添加 `data-turn-milestone-previewed={isPreviewed ? "true" : undefined}`
   - 样式组合更新为：
     ```tsx
     className={[
       "flex w-full shrink-0 items-center gap-1.5 rounded-md px-2 py-1 text-left text-xs transition-colors",
       isPreviewed
         ? "bg-raised/90 text-fg ring-1 ring-inset ring-line-strong"
         : isActive
           ? "bg-raised text-fg"
           : "text-fg-muted hover:bg-raised/60 hover:text-fg",
     ].join(" ")}
     ```

- [ ] **Step 4: Run full desktop tests and typecheck/build**

Run:
```bash
cd desktop && npm test && npm run build
```
Expected: All Vitest suites PASS, `tsc && vite build` exits 0 with zero errors.

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/TurnMilestoneRail.tsx desktop/src/components/TurnMilestoneRail.test.tsx
git commit -m "feat(desktop): sync timeline rail proximity selection with popover list"
```
