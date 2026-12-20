# Inference Speed 折线图文字横向拉伸修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 修复 `InferencePanel` 中 `ThroughputWave` 折线图因 `preserveAspectRatio="none"` 导致 Y 轴刻度文字被横向拉宽、圆点被拉成椭圆的问题。

**Architecture:** 将 `ThroughputWave` 改为「左侧原生 HTML Y 轴刻度列 + 右侧 `ResizeObserver` 实测 1:1 宽度 SVG 画布」的横向 flex 布局；移除 `<svg>` 上的 `preserveAspectRatio="none"` 与 SVG `<text>`，让刻度文本由浏览器 1:1 原生渲染、SVG 逻辑坐标系与容器实际像素宽度实时 1:1 对齐。

**Tech Stack:** React 19, TypeScript, Tailwind CSS, Vitest, @testing-library/react (jsdom)

## Global Constraints

- 严禁在 `main` 分支直接修改或提交；所有改动在 worktree 内完成并通过测试与构建。
- 仅修改 `desktop/src/components/InferencePanel.tsx` 与 `desktop/src/components/InferencePanel.test.tsx`；不引入第三方图表库，不改 `CHART_HEIGHT = 84`、`DEMO_CHART_HEIGHT = 120` 或刻度数值计算规则。
- 保留 `data-testid="inference-wave"`（含 `role="img"`、`aria-label`、`width`、`height`）、`data-testid="inference-wave-area"` 与 3 个 `data-testid="inference-wave-tick"` 契约，且任意输入下均不产出 `NaN`。

---

### Task 1: 修复 `ThroughputWave` 布局与 1:1 宽度 SVG 建系并补齐测试

**Files:**
- Modify: `desktop/src/components/InferencePanel.tsx:26-492`
- Test: `desktop/src/components/InferencePanel.test.tsx:336-381`

**Interfaces:**
- Consumes: `ThreadTelemetrySnapshot["samples"]` from `desktop/src/lib/inferenceTelemetry.ts`, `useI18n` from `desktop/src/lib/i18n`
- Produces: 更新后的内部纯函数 `computeWave(samples: ThreadTelemetrySnapshot["samples"], width: number, height: number): WaveGeometry` 与组件 `ThroughputWave({ samples, height })`（由 `InferencePanel` 渲染）

- [ ] **Step 1: 编写覆盖拉伸修复与动态宽度响应的失败测试**

在 `desktop/src/components/InferencePanel.test.tsx` 中，先更新第 336–380 行既有波形测试里把 `inference-wave-tick` 限定在 `svg.querySelectorAll` 内部的查询（改为 `screen.getAllByTestId("inference-wave-tick")`），并在其后新增 2 个测试断言：
1. `<svg data-testid="inference-wave">` 不使用 `preserveAspectRatio="none"`，且 3 个 `inference-wave-tick` 渲染为 `<svg>` 之外的原生 HTML 文本节点；
2. 当 `ResizeObserver` 汇报容器宽度变化为 `488px`（模拟演示态/宽侧栏）时，`<svg>` 的 `width` 与 `viewBox` 同步更新为 `488` 与 `0 0 488 84`，且折线坐标覆盖新宽度、无 `NaN`。

在 `desktop/src/components/InferencePanel.test.tsx` 顶部 `import` 中补充 `act`：
```ts
import { act, cleanup, fireEvent, render, screen } from "@testing-library/react";
```

将第 350–380 行的 `emptySvg.querySelectorAll('[data-testid="inference-wave-tick"]')` 等 3 处改为 `screen.getAllByTestId("inference-wave-tick")`，并新增如下测试：

```ts
  it("renders Y-axis ticks as native HTML outside the SVG without preserveAspectRatio=none", () => {
    renderPanel(activeSnapshot);
    const svg = screen.getByTestId("inference-wave");
    expect(svg.getAttribute("preserveAspectRatio")).not.toBe("none");

    const ticks = screen.getAllByTestId("inference-wave-tick");
    expect(ticks).toHaveLength(3);
    for (const tick of ticks) {
      expect(svg.contains(tick)).toBe(false);
      expect(tick.tagName.toLowerCase()).not.toBe("text");
    }
    expect(ticks.map((el) => el.textContent?.trim())).toEqual(["12", "27", "42"]);
  });

  it("matches the SVG viewBox width 1:1 to the observed container width on resize", () => {
    let resizeCallback: ResizeObserverCallback | null = null;
    const originalRO = globalThis.ResizeObserver;
    class MockResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        resizeCallback = cb;
      }
      observe() {}
      unobserve() {}
      disconnect() {}
    }
    globalThis.ResizeObserver = MockResizeObserver as unknown as typeof ResizeObserver;

    try {
      renderPanel(activeSnapshot);
      const svg = screen.getByTestId("inference-wave");
      expect(svg.getAttribute("viewBox")).toBe("0 0 240 84");

      act(() => {
        resizeCallback?.(
          [{ contentRect: { width: 488, height: 84 } } as ResizeObserverEntry],
          {} as ResizeObserver,
        );
      });

      expect(svg.getAttribute("width")).toBe("488");
      expect(svg.getAttribute("viewBox")).toBe("0 0 488 84");
      const polyline = svg.querySelector("polyline");
      expect(polyline?.getAttribute("points")).toContain("485.0,");
      expect(svg.outerHTML).not.toContain("NaN");
    } finally {
      globalThis.ResizeObserver = originalRO;
    }
  });
```

- [ ] **Step 2: 运行测试确认新测试失败**

Run: `cd desktop && npm test -- InferencePanel.test.tsx`
Expected: FAIL — 新写的 2 个测试失败（当前 `<svg>` 带有 `preserveAspectRatio="none"`、刻度仍在 `<svg>` 内部、且 `viewBox` 不随 `ResizeObserver` 宽度更新）。

- [ ] **Step 3: 实现 `computeWave` 与 `ThroughputWave` 修复**

修改 `desktop/src/components/InferencePanel.tsx`：

1. 在文件顶部的 React import 中引入 `useState`：
```ts
import { useEffect, useId, useMemo, useRef, useState } from "react";
```

2. 更新波形常量（第 26–37 行）：保留 `CHART_WIDTH = 240` 作为未测到容器宽度时的默认宽度，移除 `TICK_GUTTER` 和 `CHART_PAD_RIGHT`，改为 `PLOT_PAD_X = 3`（给末点/结算点半径 `2.5` 留出左右防裁切边距）：
```ts
/** 日常波形高度（px）；演示态加高到 `DEMO_CHART_HEIGHT`。 */
const CHART_HEIGHT = 84;
const DEMO_CHART_HEIGHT = 120;
/** 波形默认画布宽度（ResizeObserver 尚未上报或 jsdom 环境时的回退值）与内边距。 */
const CHART_WIDTH = 240;
const CHART_PAD_TOP = 6;
const CHART_PAD_BOTTOM = 6;
/** 折线绘图区左右安全边距（略大于末点半径 2.5px，避免圆点贴边被裁切）。 */
const PLOT_PAD_X = 3;
/** 空采样时使用的退化刻度上限（保证 3 档刻度且不产生 NaN）。 */
const EMPTY_PEAK = 100;
```

3. 更新 `computeWave`（第 319–401 行）接收 `width: number` 参数：
```ts
function computeWave(
  samples: ThreadTelemetrySnapshot["samples"],
  width: number,
  height: number,
): WaveGeometry {
  const safeWidth = Number.isFinite(width) && width > 0 ? width : CHART_WIDTH;
  const plotLeft = PLOT_PAD_X;
  const plotRight = Math.max(plotLeft + 1, safeWidth - PLOT_PAD_X);
  const usableW = Math.max(1, plotRight - plotLeft);
  const usableH = Math.max(1, height - CHART_PAD_TOP - CHART_PAD_BOTTOM);
  const baseline = height - CHART_PAD_BOTTOM;
  // ... 其余刻度、网格线、折线、面积与圆点计算逻辑保持不变 ...
}
```

4. 更新 `ThroughputWave`（第 407–491 行）：
   - 通过 `plotHostRef` 监听右侧画布宿主宽度（挂载时同步读一次 `getBoundingClientRect().width`，再挂 `ResizeObserver` 跟踪后续拖拽与演示态切换）；
   - 左侧渲染原生 HTML 刻度列（`relative w-8 shrink-0 select-none text-right font-mono text-[9px] leading-none text-fg-faint`），按 `wave.gridLines[index].y` 定位 3 个 `data-testid="inference-wave-tick"` 刻度（夹紧在 `[5, height - 5]` 内）；
   - 右侧 `<svg>` 使用 `width={plotWidth}`、`height={height}`、`viewBox={`0 0 ${plotWidth} ${height}`}`，`className="block w-full text-inference-accent"`，**移除 `preserveAspectRatio="none"`** 和 `<text>` 节点：

```tsx
function ThroughputWave({
  samples,
  height,
}: {
  samples: ThreadTelemetrySnapshot["samples"];
  height: number;
}) {
  const { t } = useI18n();
  const rawId = useId();
  const gradId = `inference-wave-grad-${rawId.replace(/[^a-zA-Z0-9_-]/g, "")}`;
  const plotHostRef = useRef<HTMLDivElement>(null);
  const [plotWidth, setPlotWidth] = useState(CHART_WIDTH);

  useEffect(() => {
    const el = plotHostRef.current;
    if (!el) return;

    const updateWidth = (raw: number) => {
      if (!Number.isFinite(raw) || raw <= 0) return;
      const next = Math.max(1, Math.round(raw));
      setPlotWidth((prev) => (prev === next ? prev : next));
    };

    updateWidth(el.getBoundingClientRect().width);

    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[entries.length - 1];
      if (!entry) return;
      updateWidth(entry.contentRect.width);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, []);

  const wave = useMemo(() => computeWave(samples, plotWidth, height), [samples, plotWidth, height]);

  return (
    <div className="flex items-stretch">
      <div
        className="relative w-8 shrink-0 select-none font-mono text-[9px] leading-none text-fg-faint"
        style={{ height }}
      >
        {wave.ticks.map((value, index) => {
          const y = Math.max(5, Math.min(height - 5, wave.gridLines[index].y));
          return (
            <span
              key={index}
              data-testid="inference-wave-tick"
              className="absolute right-1 -translate-y-1/2 tabular-nums"
              style={{ top: `${y}px` }}
            >
              {formatTick(value)}
            </span>
          );
        })}
      </div>
      <div ref={plotHostRef} className="min-w-0 flex-1">
        <svg
          data-testid="inference-wave"
          role="img"
          aria-label={t("inference.waveAria")}
          width={plotWidth}
          height={height}
          viewBox={`0 0 ${plotWidth} ${height}`}
          className="block w-full text-inference-accent"
        >
          <defs>
            <linearGradient id={gradId} x1="0" y1="0" x2="0" y2="1">
              <stop offset="0%" stopColor="var(--inference-wave-top)" />
              <stop offset="100%" stopColor="var(--inference-wave-top)" stopOpacity={0} />
            </linearGradient>
          </defs>
          {wave.gridLines.map((line, index) => (
            <line
              key={index}
              x1={wave.plotLeft}
              x2={wave.plotRight}
              y1={line.y}
              y2={line.y}
              stroke="var(--line)"
              strokeWidth={1}
            />
          ))}
          <polygon data-testid="inference-wave-area" fill={`url(#${gradId})`} points={wave.area} />
          <polyline
            fill="none"
            stroke="currentColor"
            strokeWidth={1.5}
            strokeLinejoin="round"
            strokeLinecap="round"
            points={wave.points}
          />
          {wave.settled.map((dot, index) => (
            <circle
              key={index}
              cx={dot.x}
              cy={dot.y}
              r={2}
              className="fill-inference-accent"
            />
          ))}
          {wave.latest && (
            <circle
              cx={wave.latest.x}
              cy={wave.latest.y}
              r={2.5}
              className="fill-inference-accent"
            />
          )}
        </svg>
      </div>
    </div>
  );
}
```

- [ ] **Step 4: 运行测试与前端构建验证**

Run: `cd desktop && npm test -- InferencePanel.test.tsx && npm run build`
Expected: 全部测试 PASS，TypeScript 类型检查与 Vite 打包零错误。

- [ ] **Step 5: 提交改动**

```bash
git add desktop/src/components/InferencePanel.tsx desktop/src/components/InferencePanel.test.tsx
git commit -m "fix(desktop): prevent horizontal stretching of inference wave ticks and dots"
```
