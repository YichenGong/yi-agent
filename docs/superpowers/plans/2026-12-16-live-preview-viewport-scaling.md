# Live Preview 视口等比缩放与侧边栏拖拽修复 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为实时预览台的固定视口预设补齐等比缩放居中渲染，并修复拖拽侧边栏时跨源 iframe 吞事件、演示加宽态拖不动及窗口 resize 不同步的问题。

**Architecture:** 先在纯逻辑模块 `desktop/src/lib/preview.ts` 新增无副作用的 `computeViewportLayout` 计算缩放系数与补偿尺寸；再在 `LivePreviewPanel.tsx` 通过 `ResizeObserver` 驱动画布舞台与 iframe 的 CSS `transform: scale(...)`（全程不重挂 iframe）；最后在 `ThreadDetailPanel.tsx` 增加拖拽透明遮罩、响应式 `window.resize` 监听以及 `demoWide` 态的拖拽联动。

**Tech Stack:** TypeScript, React 19, Tailwind CSS v4, Vitest + Testing Library (jsdom)

## Global Constraints

- **不重挂 iframe**：切换视口预设、窗口 resize、拖拽侧栏宽度期间，`<iframe data-testid="preview-frame">` 的 DOM 节点身份必须保持不变（绝不换 `key` 或拆成两个条件分支）。
- **不破坏既有宽度持久化契约**：仅进入/退出 `demoWide` 不写入 `localStorage`（`PANEL_WIDTH_STORAGE_KEY`）；只有用户真实拖拽手柄并在 `mouseup` / `blur` 收尾时才持久化。
- **语义色 token**：新增缩放比例徽标只使用现有语义 token（`bg-panel` / `bg-raised` / `border-line` / `text-fg-subtle`），禁止硬编码色值。
- **不修改既有常量**：`DEFAULT_PANEL_WIDTH`（360）、`MIN_PANEL_WIDTH`（260）、`MAX_PANEL_WIDTH`（720）、`DEMO_PREVIEW_WIDTH`（640）保持不变。
- **前端验收命令**：在 `desktop/` 下运行 `npm test` 与 `npm run build` 均必须全绿。

---

### Task 1: 在 `lib/preview.ts` 实现纯函数 `computeViewportLayout`

**Files:**
- Modify: `desktop/src/lib/preview.ts:173-190`
- Test: `desktop/src/lib/preview.test.ts:1-15, 235-248`

**Interfaces:**
- Consumes: `VIEWPORT_PRESETS`（已有）
- Produces:
  ```ts
  export interface ViewportLayout {
    scaled: boolean;
    scale: number;
    frameWidth: number | null;
    frameHeight: number | null;
    stageWidth: number | null;
    stageHeight: number | null;
  }

  export function computeViewportLayout(
    presetWidth: number | null,
    containerWidth: number,
    containerHeight: number,
  ): ViewportLayout
  ```

- [ ] **Step 1: 在 `desktop/src/lib/preview.test.ts` 添加 `computeViewportLayout` 失败测试**

在 `desktop/src/lib/preview.test.ts` 顶部 import 中加入 `computeViewportLayout`，并在文件末尾追加：

```ts
describe("computeViewportLayout", () => {
  it("keeps auto viewport unscaled and fluid", () => {
    expect(computeViewportLayout(null, 360, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: null,
      frameHeight: null,
      stageWidth: null,
      stageHeight: null,
    });
  });

  it("does not upscale when the container is at least as wide as the preset", () => {
    expect(computeViewportLayout(390, 640, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: 390,
      frameHeight: null,
      stageWidth: 390,
      stageHeight: null,
    });
    expect(computeViewportLayout(390, 390, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: 390,
      frameHeight: null,
      stageWidth: 390,
      stageHeight: null,
    });
  });

  it("scales fixed presets down proportionally and compensates height when container is narrower", () => {
    const layout = computeViewportLayout(1024, 360, 600);
    expect(layout.scaled).toBe(true);
    expect(layout.scale).toBeCloseTo(360 / 1024, 6);
    expect(layout.frameWidth).toBe(1024);
    expect(layout.frameHeight).toBe(Math.ceil(600 / (360 / 1024)));
    expect(layout.stageWidth).toBe(360);
    expect(layout.stageHeight).toBe(600);
  });

  it("falls back safely when container dimensions are zero or non-finite", () => {
    expect(computeViewportLayout(1024, 0, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: 1024,
      frameHeight: null,
      stageWidth: 1024,
      stageHeight: null,
    });
    expect(computeViewportLayout(1024, Number.NaN, 600)).toEqual({
      scaled: false,
      scale: 1,
      frameWidth: 1024,
      frameHeight: null,
      stageWidth: 1024,
      stageHeight: null,
    });
    const noHeight = computeViewportLayout(1024, 360, 0);
    expect(noHeight.scaled).toBe(true);
    expect(noHeight.frameWidth).toBe(1024);
    expect(noHeight.frameHeight).toBeNull();
    expect(noHeight.stageWidth).toBe(360);
    expect(noHeight.stageHeight).toBeNull();
  });
});
```

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/lib/preview.test.ts`
Expected: FAIL（`computeViewportLayout` 未导出）

- [ ] **Step 3: 在 `desktop/src/lib/preview.ts` 实现 `computeViewportLayout`**

在 `desktop/src/lib/preview.ts` 末尾添加：

```ts
export interface ViewportLayout {
  /** 是否处于等比缩放态（仅当固定预设宽 > 容器宽时为 true）。 */
  scaled: boolean;
  /** 缩放系数，范围 `(0, 1]`；未缩放时为 `1`。 */
  scale: number;
  /** iframe 的逻辑宽度（px）；`auto` 模式为 `null`（使用 `100%`）。 */
  frameWidth: number | null;
  /** iframe 的逻辑高度（px）；未缩放或高度未知时为 `null`（使用 `100%`）。 */
  frameHeight: number | null;
  /** 缩放后的视觉占位宽度（px）；`auto` 模式为 `null`。 */
  stageWidth: number | null;
  /** 缩放后的视觉占位高度（px）；未缩放或高度未知时为 `null`。 */
  stageHeight: number | null;
}

/**
 * 计算预览画布的等比缩放几何。
 *
 * - `presetWidth === null`（`auto`）：完全自适应容器，不做缩放。
 * - 容器宽度未知或 `>= presetWidth`：保持 1:1 渲染，绝不放大失真。
 * - 容器宽度 `< presetWidth`：按 `containerWidth / presetWidth` 缩小 iframe，并把
 *   iframe 逻辑高度按 `ceil(containerHeight / scale)` 反向拉长，使缩放后的视觉高度
 *   正好铺满容器，底部不留大块空白。
 */
export function computeViewportLayout(
  presetWidth: number | null,
  containerWidth: number,
  containerHeight: number,
): ViewportLayout {
  if (presetWidth === null) {
    return {
      scaled: false,
      scale: 1,
      frameWidth: null,
      frameHeight: null,
      stageWidth: null,
      stageHeight: null,
    };
  }

  if (
    !Number.isFinite(containerWidth) ||
    containerWidth <= 0 ||
    containerWidth >= presetWidth
  ) {
    return {
      scaled: false,
      scale: 1,
      frameWidth: presetWidth,
      frameHeight: null,
      stageWidth: presetWidth,
      stageHeight: null,
    };
  }

  const scale = containerWidth / presetWidth;
  const hasHeight = Number.isFinite(containerHeight) && containerHeight > 0;
  return {
    scaled: true,
    scale,
    frameWidth: presetWidth,
    frameHeight: hasHeight ? Math.ceil(containerHeight / scale) : null,
    stageWidth: containerWidth,
    stageHeight: hasHeight ? containerHeight : null,
  };
}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/lib/preview.test.ts`
Expected: PASS

- [ ] **Step 5: 提交 Task 1**

```bash
git add desktop/src/lib/preview.ts desktop/src/lib/preview.test.ts
git commit -m "feat(desktop): add viewport scale layout calculation for live preview"
```

---

### Task 2: 在 `LivePreviewPanel.tsx` 接入 `ResizeObserver` 等比缩放与缩放比例徽标

**Files:**
- Modify: `desktop/src/components/LivePreviewPanel.tsx:14-25, 47-60, 177-205, 361-392`
- Test: `desktop/src/components/LivePreviewPanel.test.tsx:1-20, 240-275`

**Interfaces:**
- Consumes: `computeViewportLayout` from `../lib/preview`
- Produces:
  - `data-testid="preview-canvas"`（画布滚动/观测容器）
  - `data-testid="preview-stage"`（缩放舞台容器）
  - `data-testid="preview-scale-badge"`（仅当 `layout.scaled === true` 时显示百分比，如 `35%`）

- [ ] **Step 1: 在 `desktop/src/components/LivePreviewPanel.test.tsx` 添加等比缩放与不重挂 iframe 的失败测试**

在 `describe("LivePreviewPanel", ...)` 块末尾（`reloading updates iframe src without remounting the DOM node` 之后）添加以下测试，并在 `afterEach` 中确保还原 `ResizeObserver` stub（用 `vi.unstubAllGlobals()`）：

```ts
  it("scales fixed viewport presets to fit a narrow canvas without remounting the iframe", () => {
    let observerCb: ResizeObserverCallback | null = null;
    class MockResizeObserver {
      constructor(cb: ResizeObserverCallback) {
        observerCb = cb;
      }
      observe() {}
      disconnect() {}
      unobserve() {}
    }
    vi.stubGlobal("ResizeObserver", MockResizeObserver);

    const { rerender } = render(
      <I18nProvider language="zh-CN">
        <LivePreviewPanel
          state={makeState({ viewport: "desktop" })}
          processes={[]}
          onJumpToDiff={vi.fn()}
        />
      </I18nProvider>,
    );

    const frame = screen.getByTestId("preview-frame") as HTMLIFrameElement;
    act(() => {
      observerCb?.(
        [{ contentRect: { width: 360, height: 600 } } as ResizeObserverEntry],
        {} as ResizeObserver,
      );
    });

    const expectedScale = 360 / 1024;
    expect(frame.style.width).toBe("1024px");
    expect(frame.style.height).toBe(`${Math.ceil(600 / expectedScale)}px`);
    expect(frame.style.transform).toBe(`scale(${expectedScale})`);
    expect(frame.style.transformOrigin).toBe("top left");

    const stage = screen.getByTestId("preview-stage");
    expect(stage.style.width).toBe("360px");
    expect(stage.style.height).toBe("600px");
    expect(screen.getByTestId("preview-scale-badge").textContent).toBe("35%");

    // 切回 auto：不卸载重建 iframe，撤销 transform 并隐藏缩放徽标。
    rerender(
      <I18nProvider language="zh-CN">
        <LivePreviewPanel
          state={makeState({ viewport: "auto" })}
          processes={[]}
          onJumpToDiff={vi.fn()}
        />
      </I18nProvider>,
    );
    const frameAfter = screen.getByTestId("preview-frame") as HTMLIFrameElement;
    expect(frameAfter).toBe(frame);
    expect(frameAfter.style.transform).toBe("");
    expect(screen.queryByTestId("preview-scale-badge")).toBeNull();
  });
```

并在文件顶部的 `afterEach` 中补充 `vi.unstubAllGlobals();`。

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/LivePreviewPanel.test.tsx`
Expected: FAIL（`preview-stage` / `preview-scale-badge` 不存在，`iframe.style.transform` 为空）

- [ ] **Step 3: 在 `desktop/src/components/LivePreviewPanel.tsx` 实现画布尺寸观测与缩放渲染**

1. 修改顶部 import，引入 `useEffect`, `useRef`, `useState` 与 `computeViewportLayout`：

```tsx
import { useEffect, useMemo, useRef, useState } from "react";
...
import {
  buildIframeSrc,
  computeViewportLayout,
  validatePreviewUrl,
  VIEWPORT_PRESETS,
  type ViewportId,
} from "../lib/preview";
```

2. 在 `LivePreviewPanel` 函数内（`preset` 之后）增加画布尺寸观测与 `layout` 推导：

```tsx
  const canvasRef = useRef<HTMLDivElement | null>(null);
  const [canvasSize, setCanvasSize] = useState<{ width: number; height: number }>({
    width: 0,
    height: 0,
  });

  useEffect(() => {
    const el = canvasRef.current;
    if (!el) return;
    const update = (width: number, height: number) => {
      setCanvasSize((prev) =>
        prev.width === width && prev.height === height ? prev : { width, height },
      );
    };
    const rect = el.getBoundingClientRect();
    if (rect.width > 0 || rect.height > 0) {
      update(rect.width, rect.height);
    }
    if (typeof ResizeObserver === "undefined") return;
    const observer = new ResizeObserver((entries) => {
      const entry = entries[0];
      if (!entry) return;
      update(entry.contentRect.width, entry.contentRect.height);
    });
    observer.observe(el);
    return () => observer.disconnect();
  }, [liveUrl !== null]);

  const layout = computeViewportLayout(preset.width, canvasSize.width, canvasSize.height);
```

3. 在视口预设按钮组末尾（`</div>` 之前）渲染缩放比例徽标（仅当 `layout.scaled` 为真时）：

```tsx
            {layout.scaled && (
              <span
                data-testid="preview-scale-badge"
                className="ml-0.5 rounded border border-line bg-panel px-1 py-0.5 font-mono text-[10px] tabular-nums text-fg-subtle"
              >
                {Math.round(layout.scale * 100)}%
              </span>
            )}
```

4. 更新主预览画布区（第 361-392 行），保持 `<iframe data-testid="preview-frame">` 在唯一 JSX 分支内不换 `key`：

```tsx
      {/* ── 3. 主预览画布 ─────────────────────────────────────────────── */}
      <div
        ref={canvasRef}
        data-testid="preview-canvas"
        className="relative flex min-h-0 flex-1 flex-col overflow-auto bg-panel"
      >
        {liveUrl !== null ? (
          <div
            data-testid="preview-stage"
            className={
              layout.scaled
                ? "relative mx-auto shrink-0 overflow-hidden"
                : "relative mx-auto flex min-h-0 w-full flex-1 justify-center"
            }
            style={
              layout.scaled
                ? {
                    width: `${layout.stageWidth}px`,
                    height:
                      layout.stageHeight !== null ? `${layout.stageHeight}px` : "100%",
                  }
                : preset.width !== null
                  ? { maxWidth: `${preset.width}px` }
                  : undefined
            }
          >
            {/* 刷新只改 `src`，绝不换 `key`：换 `key` 会让 React 销毁并
                重建整个 `<iframe>`，画面白屏后从零加载，滚动位置与页面里的
                登录态全丢。`buildIframeSrc` 只是给地址加一个 cache-buster。 */}
            <iframe
              data-testid="preview-frame"
              title={t("app.preview.frameTitle")}
              src={buildIframeSrc(liveUrl, state.reloadNonce)}
              className={
                layout.scaled
                  ? "block border-0 bg-surface"
                  : "h-full w-full border-0 bg-surface"
              }
              style={
                layout.scaled
                  ? {
                      width: `${layout.frameWidth}px`,
                      height:
                        layout.frameHeight !== null ? `${layout.frameHeight}px` : "100%",
                      transform: `scale(${layout.scale})`,
                      transformOrigin: "top left",
                    }
                  : undefined
              }
            />
            {state.hotReloadToast !== null && (
              <div
                data-testid="preview-hot-reload"
                role="status"
                className="pointer-events-none absolute right-2 top-2 flex max-w-[80%] items-center gap-1 rounded-full border border-line bg-raised px-2 py-0.5 text-[10px] text-fg shadow-sm"
              >
                <span className="shrink-0 font-medium">{t("app.preview.hotReload")}</span>
                {state.hotReloadToast.files.length > 0 && (
                  <span className="truncate font-mono text-fg-subtle">
                    {state.hotReloadToast.files.join(", ")}
                  </span>
                )}
              </div>
            )}
          </div>
        ) : (
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/LivePreviewPanel.test.tsx`
Expected: PASS

- [ ] **Step 5: 提交 Task 2**

```bash
git add desktop/src/components/LivePreviewPanel.tsx desktop/src/components/LivePreviewPanel.test.tsx
git commit -m "feat(desktop): scale fixed live preview viewports to fit sidebar width"
```

---

### Task 3: 在 `ThreadDetailPanel.tsx` 修复拖拽遮罩、`window.resize` 响应与 `demoWide` 拖拽联动

**Files:**
- Modify: `desktop/src/components/ThreadDetailPanel.tsx:144-250, 348-368`
- Test: `desktop/src/components/ThreadDetailPanel.test.tsx:585-670`

**Interfaces:**
- Consumes: `previewProps?.state.demoWide`, `previewProps?.state.toggleDemoWide`, `inferenceProps?.demoMode`, `inferenceProps?.onToggleDemoMode`
- Produces:
  - `data-testid="detail-panel-drag-shield"`（仅拖拽期间挂载在面板内容区之上的透明遮罩）

- [ ] **Step 1: 在 `desktop/src/components/ThreadDetailPanel.test.tsx` 添加拖拽遮罩、`demoWide` 拖拽与 `resize` 失败测试**

在 `ThreadDetailPanel.test.tsx` 的 `live preview` 测试分组末尾（`widens to 640px only in preview demo mode...` 之后）添加：

```tsx
    it("mounts a drag shield over the panel body while resizing and removes it on mouseup", () => {
      render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={previewProps}
        />,
      );
      expect(screen.queryByTestId("detail-panel-drag-shield")).toBeNull();

      const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
      fireEvent.mouseDown(handle, { clientX: 600 });
      expect(screen.getByTestId("detail-panel-drag-shield")).toBeTruthy();

      fireEvent.mouseMove(document, { clientX: 540 });
      fireEvent.mouseUp(document);
      expect(screen.queryByTestId("detail-panel-drag-shield")).toBeNull();
    });

    it("starts dragging from the effective width in demoWide mode and exits demoWide on move", () => {
      localStorage.removeItem(PANEL_WIDTH_STORAGE_KEY);
      const toggleDemoWide = vi.fn();
      const { container, rerender } = render(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={{
            ...previewProps,
            state: { ...previewState, demoWide: true, toggleDemoWide },
          }}
        />,
      );
      const initialEffective = Math.min(
        640,
        Math.max(320, Math.floor(window.innerWidth * 0.6)),
        window.innerWidth,
      );
      expect(sectionWidth(container)).toBe(`${initialEffective}px`);

      const handle = screen.getByRole("separator", { name: "调整会话详情栏宽度" });
      fireEvent.mouseDown(handle, { clientX: 500 });
      // 向右拖 100px（缩窄）：从 effectiveWidth 起算，应立即退出 demoWide 并缩到 initialEffective - 100。
      fireEvent.mouseMove(document, { clientX: 600 });
      expect(toggleDemoWide).toHaveBeenCalledTimes(1);

      // 模拟父状态因 toggleDemoWide 变为 false。
      rerender(
        <ThreadDetailPanel
          {...baseProps}
          tab="preview"
          livePreviewEnabled
          previewProps={{
            ...previewProps,
            state: { ...previewState, demoWide: false, toggleDemoWide },
          }}
        />,
      );
      fireEvent.mouseUp(document);
      expect(sectionWidth(container)).toBe(`${initialEffective - 100}px`);
    });

    it("recomputes the demoWide viewport safety cap on window resize", () => {
      const origWidth = window.innerWidth;
      Object.defineProperty(window, "innerWidth", { value: 1200, configurable: true });
      try {
        const { container } = render(
          <ThreadDetailPanel
            {...baseProps}
            tab="preview"
            livePreviewEnabled
            previewProps={{
              ...previewProps,
              state: { ...previewState, demoWide: true },
            }}
          />,
        );
        expect(sectionWidth(container)).toBe("640px");

        act(() => {
          Object.defineProperty(window, "innerWidth", { value: 800, configurable: true });
          window.dispatchEvent(new Event("resize"));
        });
        // 800 * 0.6 = 480 < 640
        expect(sectionWidth(container)).toBe("480px");
      } finally {
        Object.defineProperty(window, "innerWidth", { value: origWidth, configurable: true });
      }
    });
```

（若 `ThreadDetailPanel.test.tsx` 尚未导入 `act`，从 `@testing-library/react` 补充导入 `act`。）

- [ ] **Step 2: 运行测试确认失败**

Run: `cd desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx`
Expected: FAIL（新增三条断言失败）

- [ ] **Step 3: 在 `desktop/src/components/ThreadDetailPanel.tsx` 实现拖拽遮罩、`resize` 监听与 `demoWide` 联动**

1. 在 `ThreadDetailPanel` 函数内添加 `dragging` 和 `viewportWidth` 状态，并提前算出 `effectiveWidth`：

```tsx
  const [width, setWidth] = useState(loadPanelWidth);
  const [dragging, setDragging] = useState(false);
  const [viewportWidth, setViewportWidth] = useState(() =>
    typeof window !== "undefined" ? window.innerWidth : 0,
  );
  const widthRef = useRef(width);
  const cleanupDrag = useRef<(() => void) | null>(null);

  useEffect(() => {
    if (typeof window === "undefined") return;
    const onResize = () => setViewportWidth(window.innerWidth);
    window.addEventListener("resize", onResize);
    return () => window.removeEventListener("resize", onResize);
  }, []);

  const previewDemoActive =
    !isMobile && tab === "preview" && previewProps?.state.demoWide === true;
  const inferenceDemoActive =
    !isMobile && tab === "inference" && inferenceProps?.demoMode === true;

  const demoWidth = inferenceDemoActive
    ? viewportSafeWidth(Math.max(width, DEMO_PANEL_WIDTH), viewportWidth)
    : previewDemoActive
      ? viewportSafeWidth(Math.max(width, DEMO_PREVIEW_WIDTH), viewportWidth)
      : null;
  const effectiveWidth = demoWidth ?? width;
```

2. 更新 `onHandleDown`：从 `effectiveWidth` 起算，开启 `setDragging(true)`，`cleanup` 里恢复 `setDragging(false)`；若起拖时处于临时演示加宽态且发生实际拖动，则退出演示加宽并交由 `width` 接管：

```tsx
  const onHandleDown = (e: React.MouseEvent) => {
    e.preventDefault();
    cleanupDrag.current?.();
    const startX = e.clientX;
    const startWidth = effectiveWidth;
    let exitedDemo = false;
    const prevCursor = document.body.style.cursor;
    const prevUserSelect = document.body.style.userSelect;

    const onMove = (ev: MouseEvent) => {
      const delta = ev.clientX - startX;
      if (delta === 0) return;
      if (!exitedDemo) {
        if (previewDemoActive) {
          exitedDemo = true;
          previewProps?.state.toggleDemoWide();
        } else if (inferenceDemoActive) {
          exitedDemo = true;
          inferenceProps?.onToggleDemoMode();
        }
      }
      const next = clampPanelWidth(startWidth - delta);
      widthRef.current = next;
      setWidth(next);
    };

    const cleanup = () => {
      document.removeEventListener("mousemove", onMove);
      document.removeEventListener("mouseup", onUp);
      window.removeEventListener("blur", onBlur);
      document.body.style.cursor = prevCursor;
      document.body.style.userSelect = prevUserSelect;
      setDragging(false);
      cleanupDrag.current = null;
    };

    const onUp = () => {
      cleanup();
      savePanelWidth(widthRef.current);
    };

    const onBlur = () => {
      cleanup();
      savePanelWidth(widthRef.current);
    };

    setDragging(true);
    document.body.style.cursor = "col-resize";
    document.body.style.userSelect = "none";
    document.addEventListener("mousemove", onMove);
    document.addEventListener("mouseup", onUp);
    window.addEventListener("blur", onBlur);
    cleanupDrag.current = cleanup;
  };
```

3. 删除下方重复的旧 `demoWidth` / `effectiveWidth` 定义，并在内容容器 `<div className="relative flex min-h-0 flex-1 flex-col">` 内顶部挂载拖拽遮罩：

```tsx
      <div className="relative flex min-h-0 flex-1 flex-col">
        {dragging && (
          <div
            data-testid="detail-panel-drag-shield"
            aria-hidden="true"
            className="absolute inset-0 z-20 cursor-col-resize"
          />
        )}
```

- [ ] **Step 4: 运行测试确认通过**

Run: `cd desktop && npx vitest run src/components/ThreadDetailPanel.test.tsx`
Expected: PASS

- [ ] **Step 5: 提交 Task 3**

```bash
git add desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/ThreadDetailPanel.test.tsx
git commit -m "fix(desktop): prevent iframe drag capture and sync demoWide resizing"
```

---

### Task 4: 全量前端验证与收尾

**Files:**
- Verify only (no code edits expected unless typecheck/test reveals an issue)

- [ ] **Step 1: 运行完整前端单测与构建**

Run: `cd desktop && npm test && npm run build`
Expected: 所有 Vitest 用例通过，`tsc && vite build` 零错误退出。

- [ ] **Step 2: 检查 git 状态与提交历史**

Run: `git status && git log --oneline -5`
Expected: 工作树干净，3 个清晰 commit 对应 Task 1-3。
