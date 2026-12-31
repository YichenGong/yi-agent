# 主会话窄视口与侧边栏挤压场景下的布局缩放与文字防遮挡 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为桌面端主会话建立三栏共享宽度预算（主区保底 `360px`）、启用主区容器查询（`@container/main`），并修复窄宽度下正文、气泡、公式、工具卡片、结构化卡片、搜索栏、滚到底按钮、状态栏与输入区浮层的文字遮挡与静默裁切问题。

**Architecture:** 引入无副作用纯函数 `desktop/src/lib/layoutWidthBudget.ts` 统一分配左右两栏与主区宽度，并通过 `sidebarWidth.ts` / `panelWidth.ts` 的实时期望宽度广播与 `MainLayout` 构成单向数据流；在 `.app-main` 上声明 `@container/main`，让主会话内部所有窄宽排版响应主区自身宽度而非整窗视口断点；逐一补齐文本断词、卡片折行、浮层避让与状态栏防溢出保护。

**Tech Stack:** TypeScript, React 19, Tailwind CSS v4 (`@container`), Vitest, Testing Library, Playwright/CDP browser checks (`desktop/scripts/browser/`).

## Global Constraints

- Spec 文档：`docs/superpowers/specs/2026-12-31-main-session-narrow-layout-resilience-design.md`
- 桌面端主会话最小保底宽度：`MIN_MAIN_WIDTH = 360`（视口 `< 360` 时两栏退让为 0）；`MIN_SIDEBAR_WIDTH = 200`、`MIN_PANEL_WIDTH = 260`、`DETAIL_VIEWPORT_SAFETY_RATIO = 0.6`。
- 视口钳制只影响**展示宽度**，绝不写回 `localStorage` 覆盖用户持久化偏好；拉宽窗口后自动恢复。
- `ChatView` 的转录滚动容器（`data-transcript-scroller`）必须保持普通块级滚动容器（**禁止**加 `flex` / `flex-col`），遵守 macOS WKWebView `scrollbar-gutter` 布局约束。
- 不改动 `desktop/src-tauri/tauri.conf.json` 的 `minWidth: 900`，不改动 `ReasoningBlock` 折叠态跑马灯单行滚动逻辑。
- 所有前端单元测试在 `desktop/` 下用 `npm test`（或定向 `npx vitest run <file>`）运行，最终回归必须全绿且 `npm run build` 通过。

---

## File Structure

- Create: `desktop/src/lib/layoutWidthBudget.ts` — 三栏共享宽度预算纯函数与常量。
- Create: `desktop/src/lib/layoutWidthBudget.test.ts` — 预算算法全分支单测。
- Modify: `desktop/src/lib/panelWidth.ts` — 新增与 `sidebarWidth.ts` 对称的期望宽度实时广播（`publishPanelDesiredWidth` 等）。
- Create: `desktop/src/lib/panelWidth.test.ts` — `panelWidth` 广播单测。
- Modify: `desktop/src/components/ThreadSidebar.tsx` — 支持可选 `effectiveWidth` prop，移动端抽屉宽度上限 `min(width, 85vw)`。
- Modify: `desktop/src/components/ThreadDetailPanel.tsx` — 发布期望宽度、支持可选 `effectiveWidth` prop（未传时保持旧行为）。
- Modify: `desktop/src/components/MainLayout.tsx` — 订阅左右栏期望宽度与 `window.resize`，计算并下发三栏有效宽度；为 `.app-main` 添加 `@container/main overflow-x-hidden`；将 `SearchBar` 改为转录区顶部文档流行。
- Modify: `desktop/src/index.css` — 移动端 `.app-sidebar` `max-width: 100vw`、修正注释 800px→900px、行内 `.prose .katex` 防溢出规则。
- Modify: `desktop/src/components/ChatView.tsx` — 滚动容器 `@container/main` 响应式内边距与留白、用户气泡/附件/通知/retrying 断词与截断、底部留白缓冲。
- Modify: `desktop/src/components/UserMessageText.tsx` — 内联链接 `[overflow-wrap:anywhere]`。
- Modify: `desktop/src/components/IncomingSessionBubble.tsx` — `@ project` 与附件 chip `max-w-full truncate`。
- Modify: `desktop/src/components/ToolCallCard.tsx` — 头部工具名允许收缩截断、结果 `<pre>` 补 `overflow-x-auto break-words`。
- Modify: `desktop/src/components/ReasoningBlock.tsx` — 展开态补 `break-words [overflow-wrap:anywhere]`。
- Modify: `desktop/src/components/ApprovalBanner.tsx` — 文本补 `flex-1`、Jump 按钮补 `max-w-full truncate`。
- Modify: `desktop/src/components/HelpCard.tsx` — 命令列取消固定 `w-[8.5rem] whitespace-nowrap` 改为弹性换行，消除文字重叠。
- Modify: `desktop/src/components/ContextCard.tsx`、`UsageCard.tsx`、`ConfigCard.tsx` — 明细行与标签列支持 `@container/main` 窄宽折行/收缩、标题行 `flex-wrap`。
- Modify: `desktop/src/components/SearchBar.tsx` — 改为文档流弹性布局、移除固定 `w-40`。
- Modify: `desktop/src/components/ScrollToBottomButton.tsx` — `@max-[480px]/main` 下缩小为 `h-8 w-8 right-3 bottom-3`。
- Modify: `desktop/src/components/TurnMilestoneRail.tsx` — 修正 `railLeftPx` 边界计算防止右缘侵入正文。
- Modify: `desktop/src/components/StatusBar.tsx`、`UsagePanel.tsx`、`MessageInput.tsx`、`HomeHero.tsx`、`ModelPicker.tsx`、`ModeChip.tsx`、`AttachmentChips.tsx`、`QuoteChips.tsx`、`SlashPopup.tsx` — 窄主区防溢出与浮层边界约束。

---

### Task 1: 三栏共享宽度预算引擎（`layoutWidthBudget.ts`）与 `panelWidth` 实时广播

**Files:**
- Create: `desktop/src/lib/layoutWidthBudget.ts`
- Create: `desktop/src/lib/layoutWidthBudget.test.ts`
- Modify: `desktop/src/lib/panelWidth.ts`
- Create: `desktop/src/lib/panelWidth.test.ts`

**Interfaces:**
- Consumes: `MIN_SIDEBAR_WIDTH` from `desktop/src/lib/sidebarWidth.ts`; `DEFAULT_PANEL_WIDTH`, `MIN_PANEL_WIDTH`, `clampPanelWidth` from `desktop/src/lib/panelWidth.ts`.
- Produces:
  - `MIN_MAIN_WIDTH = 360`, `DETAIL_VIEWPORT_SAFETY_RATIO = 0.6`
  - `computeDesktopLayoutWidths(input: DesktopLayoutBudgetInput): DesktopLayoutBudgetResult`
  - `publishPanelDesiredWidth(px: number): void`, `currentPanelDesiredWidth(): number`, `subscribePanelDesiredWidth(listener: () => void): () => void`, `resetPanelDesiredWidthForTest(): void`

- [ ] **Step 1: Write failing tests for `layoutWidthBudget.ts` and `panelWidth.ts`**

Create `desktop/src/lib/layoutWidthBudget.test.ts`:

```ts
import { describe, expect, it } from "vitest";
import { computeDesktopLayoutWidths, MIN_MAIN_WIDTH } from "./layoutWidthBudget";

describe("computeDesktopLayoutWidths", () => {
  it("returns desired widths unchanged when viewportWidth is invalid", () => {
    expect(
      computeDesktopLayoutWidths({
        viewportWidth: 0,
        sidebarOpen: true,
        desiredSidebarWidth: 256,
        detailOpen: true,
        desiredDetailWidth: 360,
      }),
    ).toEqual({ sidebarWidth: 256, detailWidth: 360, mainWidth: 0 });

    expect(
      computeDesktopLayoutWidths({
        viewportWidth: Number.NaN,
        sidebarOpen: true,
        desiredSidebarWidth: 256,
        detailOpen: false,
        desiredDetailWidth: 360,
      }),
    ).toEqual({ sidebarWidth: 256, detailWidth: 0, mainWidth: 0 });
  });

  it("keeps wide desktop layouts untouched when within budget", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 1280,
      sidebarOpen: true,
      desiredSidebarWidth: 256,
      detailOpen: true,
      desiredDetailWidth: 640,
    });
    expect(res).toEqual({ sidebarWidth: 256, detailWidth: 640, mainWidth: 384 });
  });

  it("protects MIN_MAIN_WIDTH=360 on 900px viewport with both default rails open", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 900,
      sidebarOpen: true,
      desiredSidebarWidth: 256,
      detailOpen: true,
      desiredDetailWidth: 360,
    });
    expect(res).toEqual({ sidebarWidth: 229, detailWidth: 311, mainWidth: MIN_MAIN_WIDTH });
    expect(res.sidebarWidth + res.detailWidth + res.mainWidth).toBe(900);
  });

  it("protects MIN_MAIN_WIDTH=360 on 900px viewport with auto-widened 640px detail panel", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 900,
      sidebarOpen: true,
      desiredSidebarWidth: 256,
      detailOpen: true,
      desiredDetailWidth: 640,
    });
    expect(res).toEqual({ sidebarWidth: 213, detailWidth: 327, mainWidth: MIN_MAIN_WIDTH });
  });

  it("prevents overflow when sidebar is dragged to 480px and detail is 640px on 900px", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 900,
      sidebarOpen: true,
      desiredSidebarWidth: 480,
      detailOpen: true,
      desiredDetailWidth: 640,
    });
    expect(res).toEqual({ sidebarWidth: 240, detailWidth: 300, mainWidth: MIN_MAIN_WIDTH });
  });

  it("scales both rails proportionally below 820px (e.g. 768px web viewport)", () => {
    const res = computeDesktopLayoutWidths({
      viewportWidth: 768,
      sidebarOpen: true,
      desiredSidebarWidth: 256,
      detailOpen: true,
      desiredDetailWidth: 640,
    });
    expect(res).toEqual({ sidebarWidth: 177, detailWidth: 231, mainWidth: MIN_MAIN_WIDTH });
    expect(res.sidebarWidth + res.detailWidth + res.mainWidth).toBe(768);
  });

  it("handles single-rail open and caps detail at 60% viewport", () => {
    expect(
      computeDesktopLayoutWidths({
        viewportWidth: 900,
        sidebarOpen: false,
        desiredSidebarWidth: 256,
        detailOpen: true,
        desiredDetailWidth: 640,
      }),
    ).toEqual({ sidebarWidth: 0, detailWidth: 540, mainWidth: 360 });

    expect(
      computeDesktopLayoutWidths({
        viewportWidth: 900,
        sidebarOpen: true,
        desiredSidebarWidth: 480,
        detailOpen: false,
        desiredDetailWidth: 360,
      }),
    ).toEqual({ sidebarWidth: 480, detailWidth: 0, mainWidth: 420 });
  });

  it("collapses rails to 0 when viewport is narrower than MIN_MAIN_WIDTH", () => {
    expect(
      computeDesktopLayoutWidths({
        viewportWidth: 320,
        sidebarOpen: true,
        desiredSidebarWidth: 256,
        detailOpen: true,
        desiredDetailWidth: 360,
      }),
    ).toEqual({ sidebarWidth: 0, detailWidth: 0, mainWidth: 320 });
  });
});
```

Create `desktop/src/lib/panelWidth.test.ts`:

```ts
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  currentPanelDesiredWidth,
  DEFAULT_PANEL_WIDTH,
  publishPanelDesiredWidth,
  resetPanelDesiredWidthForTest,
  subscribePanelDesiredWidth,
} from "./panelWidth";

describe("panelWidth live desired broadcast", () => {
  afterEach(() => {
    resetPanelDesiredWidthForTest();
  });

  it("notifies subscribers when desired width changes and clamps bounds", () => {
    expect(currentPanelDesiredWidth()).toBe(DEFAULT_PANEL_WIDTH);
    const spy = vi.fn();
    const unsub = subscribePanelDesiredWidth(spy);

    publishPanelDesiredWidth(640);
    expect(currentPanelDesiredWidth()).toBe(640);
    expect(spy).toHaveBeenCalledTimes(1);

    publishPanelDesiredWidth(640);
    expect(spy).toHaveBeenCalledTimes(1);

    publishPanelDesiredWidth(2000);
    expect(currentPanelDesiredWidth()).toBe(960);
    expect(spy).toHaveBeenCalledTimes(2);

    unsub();
    publishPanelDesiredWidth(400);
    expect(spy).toHaveBeenCalledTimes(2);
  });
});
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd desktop && npx vitest run src/lib/layoutWidthBudget.test.ts src/lib/panelWidth.test.ts`
Expected: FAIL because `layoutWidthBudget.ts` does not exist and `publishPanelDesiredWidth` is not exported.

- [ ] **Step 3: Implement `layoutWidthBudget.ts` and extend `panelWidth.ts`**

Create `desktop/src/lib/layoutWidthBudget.ts`:

```ts
import { MIN_SIDEBAR_WIDTH } from "./sidebarWidth";
import { MIN_PANEL_WIDTH } from "./panelWidth";

/** 桌面端主会话列的保底宽度（px），防止左右两栏同时展开时把正文挤碎或归零。 */
export const MIN_MAIN_WIDTH = 360;

/** 右侧详情栏占整个视口宽度的最大比例（与历史单栏上限保持一致）。 */
export const DETAIL_VIEWPORT_SAFETY_RATIO = 0.6;

export interface DesktopLayoutBudgetInput {
  /** 当前窗口视口宽度（px）；非有限数或 <= 0 时视为未知，原样返回期望宽度。 */
  viewportWidth: number;
  sidebarOpen: boolean;
  desiredSidebarWidth: number;
  detailOpen: boolean;
  desiredDetailWidth: number;
}

export interface DesktopLayoutBudgetResult {
  sidebarWidth: number;
  detailWidth: number;
  mainWidth: number;
}

/**
 * 统一分配桌面端水平三栏（左侧栏 + 主会话区 + 右侧详情栏）的展示宽度。
 *
 * - 优先保障主会话区至少获得 `MIN_MAIN_WIDTH`（若视口本身小于该值，则侧栏退让为 0）。
 * - 仅返回临时展示宽度，绝不修改用户持久化在 localStorage 的期望宽度。
 */
export function computeDesktopLayoutWidths(
  input: DesktopLayoutBudgetInput,
): DesktopLayoutBudgetResult {
  const desiredLeft = input.sidebarOpen ? Math.max(0, input.desiredSidebarWidth) : 0;
  const desiredRight = input.detailOpen ? Math.max(0, input.desiredDetailWidth) : 0;

  if (!Number.isFinite(input.viewportWidth) || input.viewportWidth <= 0) {
    return {
      sidebarWidth: desiredLeft,
      detailWidth: desiredRight,
      mainWidth: 0,
    };
  }

  const viewportWidth = Math.floor(input.viewportWidth);
  const railBudget = Math.max(0, viewportWidth - MIN_MAIN_WIDTH);
  const detailHardCap = Math.floor(viewportWidth * DETAIL_VIEWPORT_SAFETY_RATIO);

  if (!input.sidebarOpen && !input.detailOpen) {
    return { sidebarWidth: 0, detailWidth: 0, mainWidth: viewportWidth };
  }

  if (input.sidebarOpen && !input.detailOpen) {
    const sidebarWidth = Math.min(desiredLeft, railBudget);
    return {
      sidebarWidth,
      detailWidth: 0,
      mainWidth: viewportWidth - sidebarWidth,
    };
  }

  if (!input.sidebarOpen && input.detailOpen) {
    const detailWidth = Math.min(desiredRight, detailHardCap, railBudget);
    return {
      sidebarWidth: 0,
      detailWidth,
      mainWidth: viewportWidth - detailWidth,
    };
  }

  // 左右双栏同时打开
  const cappedDetail = Math.min(desiredRight, detailHardCap);
  if (desiredLeft + cappedDetail <= railBudget) {
    return {
      sidebarWidth: desiredLeft,
      detailWidth: cappedDetail,
      mainWidth: viewportWidth - desiredLeft - cappedDetail,
    };
  }

  const minSum = MIN_SIDEBAR_WIDTH + MIN_PANEL_WIDTH;
  if (railBudget >= minSum) {
    const extra = railBudget - minSum;
    const leftNeed = Math.max(0, desiredLeft - MIN_SIDEBAR_WIDTH);
    const rightNeed = Math.max(0, cappedDetail - MIN_PANEL_WIDTH);
    const totalNeed = leftNeed + rightNeed;

    if (totalNeed === 0) {
      return {
        sidebarWidth: MIN_SIDEBAR_WIDTH,
        detailWidth: MIN_PANEL_WIDTH,
        mainWidth: viewportWidth - minSum,
      };
    }

    const leftExtra = Math.min(leftNeed, Math.round((extra * leftNeed) / totalNeed));
    const rightExtra = Math.min(rightNeed, extra - leftExtra);
    const sidebarWidth = MIN_SIDEBAR_WIDTH + leftExtra;
    const detailWidth = MIN_PANEL_WIDTH + rightExtra;
    return {
      sidebarWidth,
      detailWidth,
      mainWidth: viewportWidth - sidebarWidth - detailWidth,
    };
  }

  // 极端窄桌面窗口（768..819px）：按最小宽度比例缩减两栏，仍保住主区
  const sidebarWidth = Math.floor((railBudget * MIN_SIDEBAR_WIDTH) / minSum);
  const detailWidth = railBudget - sidebarWidth;
  return {
    sidebarWidth,
    detailWidth,
    mainWidth: viewportWidth - sidebarWidth - detailWidth,
  };
}
```

Append to `desktop/src/lib/panelWidth.ts`:

```ts
let livePanelDesiredWidth = DEFAULT_PANEL_WIDTH;
const panelWidthListeners = new Set<() => void>();

/** 右侧详情栏期望宽度（含自动加宽）变化时广播，供三栏共享预算计算。 */
export function publishPanelDesiredWidth(px: number): void {
  const next = clampPanelWidth(px);
  if (next === livePanelDesiredWidth) return;
  livePanelDesiredWidth = next;
  for (const listener of [...panelWidthListeners]) listener();
}

export function currentPanelDesiredWidth(): number {
  return livePanelDesiredWidth;
}

export function subscribePanelDesiredWidth(listener: () => void): () => void {
  panelWidthListeners.add(listener);
  return () => {
    panelWidthListeners.delete(listener);
  };
}

export function resetPanelDesiredWidthForTest(): void {
  livePanelDesiredWidth = DEFAULT_PANEL_WIDTH;
  for (const listener of [...panelWidthListeners]) listener();
}
```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/lib/layoutWidthBudget.test.ts src/lib/panelWidth.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/layoutWidthBudget.ts desktop/src/lib/layoutWidthBudget.test.ts desktop/src/lib/panelWidth.ts desktop/src/lib/panelWidth.test.ts
git commit -m "feat(desktop): add shared three-column layout width budget"
```

---

### Task 2: 接线三栏宽度预算、启用 `.app-main` 容器查询并修复移动端抽屉溢出

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx` (props + `<aside style>` + 拖拽起点)
- Modify: `desktop/src/components/ThreadDetailPanel.tsx` (props + `publishPanelDesiredWidth` + `effectiveWidth`)
- Modify: `desktop/src/components/MainLayout.tsx` (`viewportWidth` + 订阅预算 + 下发 `effectiveWidth` + `@container/main overflow-x-hidden`)
- Modify: `desktop/src/index.css:567-605` (移动端 `.app-sidebar` `max-width: 100vw` + 注释 800→900)
- Test: `desktop/src/components/ThreadSidebar.test.tsx`, `desktop/src/components/ThreadDetailPanel.test.tsx`

**Interfaces:**
- Consumes: `computeDesktopLayoutWidths` from `desktop/src/lib/layoutWidthBudget.ts`; `subscribeSidebarWidth`, `currentSidebarWidth` from `desktop/src/lib/sidebarWidth.ts`; `publishPanelDesiredWidth`, `subscribePanelDesiredWidth`, `currentPanelDesiredWidth` from `desktop/src/lib/panelWidth.ts`.
- Produces:
  - `ThreadSidebar` optional prop `effectiveWidth?: number`
  - `ThreadDetailPanel` optional prop `effectiveWidth?: number`
  - `.app-main` container query context `@container/main`

- [ ] **Step 1: Add failing tests for `effectiveWidth` override and mobile drawer max-width**

In `desktop/src/components/ThreadSidebar.test.tsx`, add a test verifying:
1. When `effectiveWidth={213}` is passed on desktop, `<aside>` renders `style.width === "213px"` while leaving persisted width intact.
2. When `isMobile={true}` and saved width is `480`, `<aside>` renders `style.width === "min(480px, 85vw)"`.

In `desktop/src/components/ThreadDetailPanel.test.tsx`, add a test verifying:
1. When `effectiveWidth={311}` is passed on desktop, `<aside>` renders `style.width === "311px"` and switches `isDrawerMode` based on `311 < 480`.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/components/ThreadDetailPanel.test.tsx`
Expected: FAIL on the new assertions.

- [ ] **Step 3: Wire `ThreadSidebar`, `ThreadDetailPanel`, `MainLayout`, and `index.css`**

1. In `desktop/src/components/ThreadSidebar.tsx`:
   - Add optional prop `effectiveWidth?: number;` to `ThreadSidebarProps`.
   - Compute `const renderedWidth = !isMobile && effectiveWidth !== undefined ? effectiveWidth : width;`.
   - On drag start (`onHandleDown`), initialize `const startWidth = renderedWidth;` so dragging starts smoothly from what the user actually sees.
   - On `<aside>` (line ~2652):
     `style={{ width: isMobile ? `min(${width}px, 85vw)` : renderedWidth }}`

2. In `desktop/src/components/ThreadDetailPanel.tsx`:
   - Add optional prop `effectiveWidth?: number;` to `ThreadDetailPanelProps`.
   - Compute `const desiredWidth = previewDemoActive ? Math.max(width, DEMO_PREVIEW_WIDTH) : fileSplitWideActive ? Math.max(width, SPLIT_FILE_PANEL_WIDTH) : width;`.
   - Broadcast `desiredWidth` in `useEffect(() => { publishPanelDesiredWidth(desiredWidth); }, [desiredWidth]);`.
   - Compute `const effectiveWidth = effectiveWidthProp !== undefined && !isMobile ? effectiveWidthProp : (autoWideWidth ?? viewportSafeWidth(width, viewportWidth));` (keeping `splitWidthIfTreeOpen` / `drawerModeWhenTreeOpen` consistent when `effectiveWidthProp` is provided).

3. In `desktop/src/components/MainLayout.tsx`:
   - Track `viewportWidth` via `useState(() => (typeof window !== "undefined" ? window.innerWidth : 0))` + `resize` listener.
   - Subscribe to `sidebarDesiredWidth` via `useSyncExternalStore(subscribeSidebarWidth, currentSidebarWidth)` and `detailDesiredWidth` via `useSyncExternalStore(subscribePanelDesiredWidth, currentPanelDesiredWidth)`.
   - Compute:
     ```ts
     const detailPanelVisible = Boolean(sess.currentId && sess.panelOpen && !isMobile);
     const sidebarVisible = !isMobile && !sess.sidebarCollapsed;
     const layoutBudget = useMemo(
       () =>
         computeDesktopLayoutWidths({
           viewportWidth,
           sidebarOpen: sidebarVisible,
           desiredSidebarWidth: sidebarDesiredWidth,
           detailOpen: detailPanelVisible,
           desiredDetailWidth: detailDesiredWidth,
         }),
       [viewportWidth, sidebarVisible, sidebarDesiredWidth, detailPanelVisible, detailDesiredWidth],
     );
     ```
   - Pass `effectiveWidth={isMobile ? undefined : layoutBudget.sidebarWidth}` to `<ThreadSidebar>` and `effectiveWidth={layoutBudget.detailWidth}` to `<ThreadDetailPanel>`.
   - Add `overflow-x-hidden` to the horizontal main row (`MainLayout.tsx:1096`: `flex min-h-0 flex-1 flex-row overflow-x-hidden`) and `@container/main overflow-x-hidden` to `.app-main` (`MainLayout.tsx:1174`: `app-main @container/main relative flex min-w-0 flex-1 flex-col overflow-x-hidden`).

4. In `desktop/src/index.css`:
   - Under `.app-sidebar` mobile rule (~line 567), add `max-width: 100vw;`.
   - Update comment at line 601 from `最小 800px` to `最小 900px`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx src/components/ThreadDetailPanel.test.tsx src/App.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/ThreadSidebar.test.tsx desktop/src/components/ThreadDetailPanel.tsx desktop/src/components/ThreadDetailPanel.test.tsx desktop/src/components/MainLayout.tsx desktop/src/index.css
git commit -m "feat(desktop): enforce shared three-column width budget and main container query"
```

---

### Task 3: 主会话正文、气泡、数学公式与推理块防裁切

**Files:**
- Modify: `desktop/src/components/ChatView.tsx:213-268, 2347-2355, 2488`
- Modify: `desktop/src/components/UserMessageText.tsx:29-35`
- Modify: `desktop/src/components/IncomingSessionBubble.tsx:146-169`
- Modify: `desktop/src/components/ReasoningBlock.tsx:350-359`
- Modify: `desktop/src/index.css:1078-1094`
- Test: `desktop/src/components/ChatView.test.tsx`, `desktop/src/components/ReasoningBlock.test.tsx`, `desktop/src/components/IncomingSessionBubble.test.tsx`

**Interfaces:**
- Consumes: `@container/main` from Task 2.
- Produces: 容器响应式内边距、长词/长路径/行内公式防裁切保护。

- [ ] **Step 1: Add failing tests for bubble/attachment/reasoning wrap classes**

In `desktop/src/components/ChatView.test.tsx`, assert:
1. User message bubble contains `break-words` and `[overflow-wrap:anywhere]` and `min-w-0`.
2. User message attachment chip (`data-testid="bubble-attachment"`) contains `max-w-full` and `truncate`.
3. Notice pill (`data-testid="notice"`) contains `max-w-full` and `break-words`.
4. Scroller (`data-transcript-scroller`) uses `@[520px]/main:px-4` and `px-2.5` (not unconditional `md:[scrollbar-gutter:stable_both-edges]`).

In `desktop/src/components/ReasoningBlock.test.tsx`, assert expanded reasoning body contains `break-words`.
In `desktop/src/components/IncomingSessionBubble.test.tsx`, assert project chip and attachment chip contain `max-w-full` and `truncate`.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx src/components/ReasoningBlock.test.tsx src/components/IncomingSessionBubble.test.tsx`
Expected: FAIL on the new assertions.

- [ ] **Step 3: Apply fixes**

1. `desktop/src/components/ChatView.tsx`:
   - Line 213-224 (`notice`): add `max-w-full break-words`.
   - Line 249 (user bubble): change to `my-1 min-w-0 max-w-[80%] self-end rounded-lg bg-blue-600 px-3 py-2 text-sm whitespace-pre-wrap break-words [overflow-wrap:anywhere] text-white`.
   - Line 258 (attachment chip): add `max-w-full min-w-0 truncate`.
   - Line 2347 (`data-transcript-scroller`): change to `subtle-scrollbar min-w-0 flex-1 overflow-x-hidden overflow-y-auto px-2.5 py-3 @[520px]/main:px-4 @[520px]/main:[scrollbar-gutter:stable_both-edges]` (keep block container, do NOT add `flex`).
   - Line 2354 (`data-transcript-content`): add `pb-10` so scrolled-near-bottom text stays clear of `ScrollToBottomButton`.
   - Line 2488 (retrying banner): add `break-words`.
2. `desktop/src/components/UserMessageText.tsx:29-35`: add `[overflow-wrap:anywhere]` to inline link elements.
3. `desktop/src/components/IncomingSessionBubble.tsx:146-169`: add `max-w-full truncate` to `@ project` chip and attachment chips.
4. `desktop/src/components/ReasoningBlock.tsx:353`: change `<div className="mt-1 whitespace-pre-wrap">` to `<div className="mt-1 whitespace-pre-wrap break-words [overflow-wrap:anywhere]">`.
5. `desktop/src/index.css:1079-1093`:
   ```css
   .prose .katex {
     color: inherit;
     font-size: 1.1em;
     max-width: 100%;
     overflow-x: auto;
     overflow-y: hidden;
     display: inline-block;
     vertical-align: middle;
   }

   .prose .katex-display {
     overflow-x: auto;
     overflow-y: hidden;
     max-width: 100%;
     padding: 0.25rem 0;
   }

   .prose .katex-display > .katex {
     display: block;
     overflow-x: visible;
     white-space: nowrap;
   }
   ```

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/ChatView.test.tsx src/components/ReasoningBlock.test.tsx src/components/IncomingSessionBubble.test.tsx src/components/UserMessageText.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ChatView.tsx desktop/src/components/ChatView.test.tsx desktop/src/components/UserMessageText.tsx desktop/src/components/IncomingSessionBubble.tsx desktop/src/components/IncomingSessionBubble.test.tsx desktop/src/components/ReasoningBlock.tsx desktop/src/components/ReasoningBlock.test.tsx desktop/src/index.css
git commit -m "fix(desktop): prevent text clipping in chat bubbles, inline math, and reasoning blocks"
```

---

### Task 4: 工具调用卡片、审批横幅与结构化信息卡片防重叠与防挤压

**Files:**
- Modify: `desktop/src/components/ToolCallCard.tsx:265-290, 341`
- Modify: `desktop/src/components/ApprovalBanner.tsx:26-43`
- Modify: `desktop/src/components/HelpCard.tsx:42-99`
- Modify: `desktop/src/components/ContextCard.tsx:135-210`
- Modify: `desktop/src/components/UsageCard.tsx:28-68`
- Modify: `desktop/src/components/ConfigCard.tsx:135-145`
- Test: `desktop/src/components/ToolCallCard.test.tsx`, `desktop/src/components/HelpCard.test.tsx`, `desktop/src/components/ContextCard.test.tsx`, `desktop/src/components/ApprovalBanner.test.tsx`

**Interfaces:**
- Consumes: `@container/main` from Task 2.
- Produces: 窄主区下工具名/状态共存、命令不覆盖说明、上下文明细标签完整可读。

- [ ] **Step 1: Add failing tests for ToolCallCard, HelpCard, ContextCard, and ApprovalBanner**

1. `ToolCallCard.test.tsx`: assert tool name span has `min-w-0` and `truncate` (not `shrink-0`) and result `<pre>` has `overflow-x-auto` and `break-words`.
2. `HelpCard.test.tsx`: assert `CommandLabel` does not have `whitespace-nowrap` with fixed `w-[8.5rem]`, and catalog row has `flex-wrap`.
3. `ContextCard.test.tsx`: assert header row has `flex-wrap` and breakdown row has `flex-wrap`.
4. `ApprovalBanner.test.tsx`: assert jump button has `max-w-full` and `truncate`.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/ToolCallCard.test.tsx src/components/HelpCard.test.tsx src/components/ContextCard.test.tsx src/components/ApprovalBanner.test.tsx`
Expected: FAIL on the new assertions.

- [ ] **Step 3: Apply fixes**

1. `desktop/src/components/ToolCallCard.tsx`:
   - Line 266: change `<span className="shrink-0 font-mono font-medium text-fg">` to:
     ```tsx
     <span
       className={`min-w-0 truncate font-mono font-medium text-fg ${summary ? "max-w-[55%] shrink" : "flex-1"}`}
       title={item.name || t("tool.unknownName")}
     >
     ```
   - Line 341 (result `<pre>`): add `overflow-x-auto break-words`.
2. `desktop/src/components/ApprovalBanner.tsx`:
   - Line 28: add `flex-1` to summary text span.
   - Line 39: add `max-w-full truncate` to jump `<button>`.
3. `desktop/src/components/HelpCard.tsx`:
   - Line 44 (`CommandLabel`): change `w-[8.5rem] shrink-0 whitespace-nowrap font-mono text-fg` to `min-w-[8.5rem] max-w-full break-words font-mono text-fg`.
   - Line 69 (catalog row): change `flex gap-3` to `flex flex-wrap gap-x-3 gap-y-0.5`.
   - Line 89 / 98 (detail label): change `w-24 shrink-0` to `w-20 shrink-0 @[480px]/main:w-24`.
4. `desktop/src/components/ContextCard.tsx`:
   - Line 138: `w-20 shrink-0 @[480px]/main:w-24`.
   - Line 160-180 (breakdown row):
     ```tsx
     <div className="flex flex-wrap items-baseline gap-x-2 gap-y-0.5 @[460px]/main:flex-nowrap @[460px]/main:gap-3">
       <span className="flex min-w-[7rem] flex-1 items-center gap-1.5">
         ...
       </span>
       <div className="ml-auto flex shrink-0 items-baseline gap-2 @[460px]/main:gap-3">
         <span className="w-12 text-right tabular-nums text-fg-subtle @[460px]/main:w-14">{countText(row, t)}</span>
         <span className="w-16 text-right tabular-nums text-fg @[460px]/main:w-20">{thousands(row.tokens)}</span>
         <span className="w-11 text-right tabular-nums text-fg-subtle @[460px]/main:w-12">{`${share.toFixed(1)}%`}</span>
       </div>
     </div>
     ```
   - Line 197 (header row): add `flex-wrap`.
5. `desktop/src/components/UsageCard.tsx:30,43,61,65` & `desktop/src/components/ConfigCard.tsx:139`: change `w-24 shrink-0` to `w-20 shrink-0 @[480px]/main:w-24`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/ToolCallCard.test.tsx src/components/HelpCard.test.tsx src/components/ContextCard.test.tsx src/components/UsageCard.test.tsx src/components/ConfigCard.test.tsx src/components/ApprovalBanner.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/ToolCallCard.tsx desktop/src/components/ToolCallCard.test.tsx desktop/src/components/ApprovalBanner.tsx desktop/src/components/ApprovalBanner.test.tsx desktop/src/components/HelpCard.tsx desktop/src/components/HelpCard.test.tsx desktop/src/components/ContextCard.tsx desktop/src/components/ContextCard.test.tsx desktop/src/components/UsageCard.tsx desktop/src/components/ConfigCard.tsx
git commit -m "fix(desktop): prevent overlap and label collapse in tool and info cards"
```

---

### Task 5: 搜索栏、滚到底按钮与里程碑轨道避让正文

**Files:**
- Modify: `desktop/src/components/SearchBar.tsx:45-95`
- Modify: `desktop/src/components/MainLayout.tsx:1320-1565` (将 `SearchBar` 渲染于转录滚动区上方文档流)
- Modify: `desktop/src/components/ScrollToBottomButton.tsx:45-55`
- Modify: `desktop/src/components/TurnMilestoneRail.tsx:435-445`
- Test: `desktop/src/components/SearchBar.test.tsx`, `desktop/src/components/ScrollToBottomButton.test.tsx`, `desktop/src/components/TurnMilestoneRail.test.tsx`

**Interfaces:**
- Consumes: `@container/main` from Task 2.
- Produces: 文档流内无遮挡 `SearchBar`、窄主区紧凑 `ScrollToBottomButton`、不侵入正文边界的 `TurnMilestoneRail`。

- [ ] **Step 1: Add failing tests for SearchBar, ScrollToBottomButton, and TurnMilestoneRail**

1. `SearchBar.test.tsx`: assert `role="search"` container does NOT use `absolute` positioning and input uses `min-w-0 flex-1` instead of fixed `w-40`.
2. `ScrollToBottomButton.test.tsx`: assert button includes `@max-[480px]/main:h-8` and `@max-[480px]/main:w-8`.
3. `TurnMilestoneRail.test.tsx`: assert when `leftSlack === 48`, computed rail `left` + `36` <= `48` (does not intrude into content column).

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/SearchBar.test.tsx src/components/ScrollToBottomButton.test.tsx src/components/TurnMilestoneRail.test.tsx`
Expected: FAIL on the new assertions.

- [ ] **Step 3: Apply fixes**

1. `desktop/src/components/SearchBar.tsx`:
   - Change outer `div[role="search"]` class from `absolute right-3 top-3 z-20 flex items-center gap-2 rounded-md border border-line-strong bg-panel px-2 py-1 shadow-lg` to:
     `flex w-full shrink-0 items-center justify-end border-b border-line bg-panel px-3 py-1.5`
   - Wrap inner controls in `<div className="flex w-full max-w-sm min-w-0 items-center gap-2 rounded-md border border-line-strong bg-surface px-2 py-1">`.
   - Change `<input>` class from `w-40 bg-transparent ...` to `min-w-0 flex-1 bg-transparent text-sm text-fg outline-none placeholder:text-fg-subtle`.
2. `desktop/src/components/MainLayout.tsx`:
   - Move `{searchBar}` inside the transcript wrapper (`MainLayout.tsx:1327`) **before** `<ChatView>` (and in empty home view above the scroller) so it sits cleanly in document flow and never covers message text.
3. `desktop/src/components/ScrollToBottomButton.tsx:47`:
   - Add `@max-[480px]/main:right-3 @max-[480px]/main:bottom-3 @max-[480px]/main:h-8 @max-[480px]/main:w-8`.
4. `desktop/src/components/TurnMilestoneRail.tsx:439`:
   - Change `const railLeftPx = Math.max(8, Math.min(Math.floor(leftSlack / 2) - 10, leftSlack - 28));` to:
     `const railLeftPx = Math.max(4, Math.min(Math.floor((leftSlack - 36) / 2), leftSlack - 36));`

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/SearchBar.test.tsx src/components/ScrollToBottomButton.test.tsx src/components/TurnMilestoneRail.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/SearchBar.tsx desktop/src/components/SearchBar.test.tsx desktop/src/components/MainLayout.tsx desktop/src/components/ScrollToBottomButton.tsx desktop/src/components/ScrollToBottomButton.test.tsx desktop/src/components/TurnMilestoneRail.tsx desktop/src/components/TurnMilestoneRail.test.tsx
git commit -m "fix(desktop): prevent search bar, scroll button, and milestone rail from overlapping text"
```

---

### Task 6: 状态栏、输入区芯片与弹出菜单窄宽收口

**Files:**
- Modify: `desktop/src/components/StatusBar.tsx:361-405`
- Modify: `desktop/src/components/UsagePanel.tsx:60-64`
- Modify: `desktop/src/components/ModelPicker.tsx:328-355, 394-418`
- Modify: `desktop/src/components/ModeChip.tsx:118-160`
- Modify: `desktop/src/components/AttachmentChips.tsx:100-136`
- Modify: `desktop/src/components/QuoteChips.tsx:48-58`
- Modify: `desktop/src/components/SlashPopup.tsx:28-38`
- Modify: `desktop/src/components/MessageInput.tsx:1481, 1514`
- Modify: `desktop/src/components/HomeHero.tsx:13`
- Test: `desktop/src/components/StatusBar.test.tsx`, `desktop/src/components/AttachmentChips.test.tsx`, `desktop/src/components/QuoteChips.test.tsx`, `desktop/src/components/ModelPicker.test.tsx`, `desktop/src/components/SlashPopup.test.tsx`

**Interfaces:**
- Consumes: `@container/main` from Task 2.
- Produces: 窄主区下状态栏不溢出、芯片不撑破卡片、下拉菜单不越界。

- [ ] **Step 1: Add failing tests for StatusBar, AttachmentChips, QuoteChips, ModelPicker, and SlashPopup**

1. `StatusBar.test.tsx`: assert `.app-statusbar` has `min-w-0` and `overflow-hidden`, and right group has `min-w-0`.
2. `AttachmentChips.test.tsx`: assert chip container has `max-w-full` and `min-w-0`.
3. `QuoteChips.test.tsx`: assert quote chip has `max-w-[min(18rem,100%)]`.
4. `ModelPicker.test.tsx`: assert menu has `max-w-[min(20rem,calc(100vw-2rem))]`.
5. `SlashPopup.test.tsx`: assert command label span has `truncate` and `max-w-[60%]`.

- [ ] **Step 2: Run targeted tests to verify they fail**

Run: `cd desktop && npx vitest run src/components/StatusBar.test.tsx src/components/AttachmentChips.test.tsx src/components/QuoteChips.test.tsx src/components/ModelPicker.test.tsx src/components/SlashPopup.test.tsx`
Expected: FAIL on the new assertions.

- [ ] **Step 3: Apply fixes**

1. `desktop/src/components/StatusBar.tsx`:
   - Line 361: `app-statusbar relative flex h-[var(--app-footer-height)] min-w-0 shrink-0 items-center gap-2 overflow-hidden border-t border-line bg-panel px-2.5 text-xs text-fg-muted @[520px]/main:gap-3 @[520px]/main:px-4`
   - Line 381 (remote badge): change `shrink-0` to `min-w-0 shrink`; line 387 `({remoteEnvironment.host})` span add `hidden @[560px]/main:inline`.
   - Line 400 (right group): `ml-auto flex min-w-0 shrink items-center gap-2 overflow-hidden whitespace-nowrap @[520px]/main:gap-3`.
2. `desktop/src/components/UsagePanel.tsx:62`: add `max-w-[calc(100%-2rem)]`.
3. `desktop/src/components/ModelPicker.tsx`:
   - Lines 328 & 394 (menus): add `max-w-[min(20rem,calc(100vw-2rem))]` and ensure menu item text spans have `truncate`.
   - Lines 350 & 415 (error `<p>`): add `max-w-full break-words`.
4. `desktop/src/components/ModeChip.tsx`:
   - Line 118 (trigger button): add `min-w-0 max-w-full truncate`.
   - Line 155 (menu): add `max-w-[calc(100vw-2rem)]`.
5. `desktop/src/components/AttachmentChips.tsx`:
   - Line 103 (chip): add `max-w-full min-w-0`.
   - Line 123 (filename): `min-w-0 flex-1 max-w-[11rem] truncate font-medium text-fg`.
   - Line 131 (remove button): change `-right-1.5 -top-1.5` to `-right-1 -top-1`.
6. `desktop/src/components/QuoteChips.tsx:49`: change `max-w-[18rem]` to `max-w-[min(18rem,100%)]`.
7. `desktop/src/components/SlashPopup.tsx:31`: add `min-w-0 max-w-[60%] shrink-0 truncate` to command span.
8. `desktop/src/components/MessageInput.tsx:1481, 1514` & `desktop/src/components/HomeHero.tsx:13`: mirror `max-md:` layout variants with `@max-[480px]/main:` so narrow desktop main columns match mobile wrapping/typography.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cd desktop && npx vitest run src/components/StatusBar.test.tsx src/components/AttachmentChips.test.tsx src/components/QuoteChips.test.tsx src/components/ModelPicker.test.tsx src/components/SlashPopup.test.tsx src/components/ModeChip.test.tsx src/components/MessageInput.test.tsx src/components/HomeHero.test.tsx`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/components/StatusBar.tsx desktop/src/components/StatusBar.test.tsx desktop/src/components/UsagePanel.tsx desktop/src/components/ModelPicker.tsx desktop/src/components/ModelPicker.test.tsx desktop/src/components/ModeChip.tsx desktop/src/components/AttachmentChips.tsx desktop/src/components/AttachmentChips.test.tsx desktop/src/components/QuoteChips.tsx desktop/src/components/QuoteChips.test.tsx desktop/src/components/SlashPopup.tsx desktop/src/components/SlashPopup.test.tsx desktop/src/components/MessageInput.tsx desktop/src/components/HomeHero.tsx
git commit -m "fix(desktop): harden status bar, composer chips, and popovers for narrow main column"
```

---

### Task 7: 全量桌面端单测、构建、浏览器自动化回归与窄视口截图验收

**Files:**
- Verify only (no code edits expected unless a regression is uncovered).

- [ ] **Step 1: Run full desktop unit test suite and production build**

Run: `cd desktop && npm test && npm run build`
Expected: All Vitest tests pass and `tsc && vite build` succeeds with 0 errors.

- [ ] **Step 2: Run browser layout & regression checks**

Run: `cd desktop && npm run test:browser:session-view && npm run test:browser:composer-alignment && npm run test:browser:reasoning-marquee`
Expected: All 3 browser checks PASS.

- [ ] **Step 3: Visual screenshot check under narrow viewport**

Run: `cd desktop && npm run shot -- --page session-view --viewport 650x820`
Inspect the generated PNG with `view_image` to verify text legibility, no clipping, and no overlapping controls.
