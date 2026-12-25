# iOS / 移动端 Session 列表下拉刷新 Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** 为移动端（iOS WKWebView 与手机端 Web）的 `ThreadSidebar` 会话列表增加下拉刷新手势与状态指示条，在线时并行刷新会话、工作区与看板，离线时短暂提示未连接后回弹。

**Architecture:** 新增独立的 `desktop/src/lib/usePullToRefresh.ts` 纯函数与 Touch 手势 Hook，管理 5 态状态机（`idle` / `pulling` / `armed` / `refreshing` / `feedback`）与阻尼计算；在 `ThreadSidebar.tsx` 移动端滚动容器顶部接入指示条并在 `MainLayout.tsx` 绑定并行刷新回调；补充中英文 i18n 文案与单测/组件测试。

**Tech Stack:** React 19, TypeScript, Tailwind CSS, Vitest + `@testing-library/react` (jsdom).

## Global Constraints

- 仅在 `isMobile === true` 且传入 `onRefresh` 时启用下拉刷新；桌面端（`isMobile === false`）不注册 touch 监听、不渲染指示条 DOM。
- 在线触发刷新并行调用 `sess.refreshThreads()`、`sess.refreshWorkspaces()` 与 `refreshKanbanAdded()`，以 `refreshThreads()` 返回非 `null` 判定成功。
- 离线（`refreshOffline === true`）下拉松手不调用 `onRefresh`，显示「未连接 / Offline」约 `900ms` 后回弹至 `idle`，不自动触发重连。
- 严格遵守 `CLAUDE.md`：不在 `main` 上直接修改或提交；提交前在 `yi-agent-rs/` 下跑 `cargo fmt --all` 与 `just ci` 全绿，并同步更新 `docs/project-management/` 进度记录。

---

### Task 1: 新增中英文 i18n 文案

**Files:**
- Modify: `desktop/src/lib/i18n/messages/zh/shell.ts:248-255`
- Modify: `desktop/src/lib/i18n/messages/en/shell.ts:229-236`

**Interfaces:**
- Produces: i18n keys `"sidebar.pullToRefresh"`, `"sidebar.releaseToRefresh"`, `"sidebar.refreshing"`, `"sidebar.refreshOffline"`, `"sidebar.refreshFailed"` in both `zh` and `en` message catalogs.

- [ ] **Step 1: 在中文与英文 `shell.ts` 添加 5 条 `sidebar.*` 下拉刷新文案**

在 `desktop/src/lib/i18n/messages/zh/shell.ts` 的 `"sidebar.noMatches": "无匹配会话",` 之后添加：

```ts
  "sidebar.pullToRefresh": "下拉刷新",
  "sidebar.releaseToRefresh": "松手刷新",
  "sidebar.refreshing": "刷新中…",
  "sidebar.refreshOffline": "未连接",
  "sidebar.refreshFailed": "刷新失败",
```

在 `desktop/src/lib/i18n/messages/en/shell.ts` 的 `"sidebar.noMatches": "No matching sessions",` 之后添加：

```ts
  "sidebar.pullToRefresh": "Pull to refresh",
  "sidebar.releaseToRefresh": "Release to refresh",
  "sidebar.refreshing": "Refreshing…",
  "sidebar.refreshOffline": "Offline",
  "sidebar.refreshFailed": "Refresh failed",
```

- [ ] **Step 2: 运行 i18n 测试验证中英文键完全对齐**

Run: `cd desktop && npx vitest run src/lib/i18n`
Expected: PASS（全部 i18n 键一致性测试通过）

- [ ] **Step 3: Commit**

```bash
git add desktop/src/lib/i18n/messages/zh/shell.ts desktop/src/lib/i18n/messages/en/shell.ts
git commit -m "feat(desktop): add i18n strings for sidebar pull-to-refresh"
```

---

### Task 2: 实现 `usePullToRefresh` 纯逻辑与 Touch 手势 Hook（TDD）

**Files:**
- Create: `desktop/src/lib/usePullToRefresh.ts`
- Create: `desktop/src/lib/usePullToRefresh.test.ts`

**Interfaces:**
- Consumes: React `useEffect`, `useRef`, `useState`, `type RefObject`.
- Produces:
  - Constants: `PULL_START_DEADZONE_PX`, `PULL_THRESHOLD_PX`, `PULL_MAX_PX`, `PULL_DAMPING`, `REFRESHING_HEIGHT_PX`, `MIN_REFRESH_DURATION_MS`, `FEEDBACK_DURATION_MS`
  - Types: `PullPhase`, `PullFeedbackKind`, `PullToRefreshState`, `UsePullToRefreshOptions`
  - Functions: `computePullDistance(rawDy: number): number`, `shouldIgnorePullStart(target: EventTarget | null): boolean`, `usePullToRefresh(options: UsePullToRefreshOptions): PullToRefreshState`

- [ ] **Step 1: 编写失败的单元测试 `desktop/src/lib/usePullToRefresh.test.ts`**

```ts
/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { renderHook, act } from "@testing-library/react";
import { useRef } from "react";
import {
  computePullDistance,
  shouldIgnorePullStart,
  usePullToRefresh,
  PULL_START_DEADZONE_PX,
  PULL_THRESHOLD_PX,
  PULL_MAX_PX,
  REFRESHING_HEIGHT_PX,
  MIN_REFRESH_DURATION_MS,
  FEEDBACK_DURATION_MS,
} from "./usePullToRefresh";

afterEach(() => {
  vi.useRealTimers();
});

function dispatchTouch(
  el: HTMLElement,
  type: "touchstart" | "touchmove" | "touchend" | "touchcancel",
  points: Array<{ clientX: number; clientY: number; identifier?: number }>,
  target?: EventTarget,
) {
  const touches = points.map((p, idx) => ({
    clientX: p.clientX,
    clientY: p.clientY,
    identifier: p.identifier ?? idx,
    target: target ?? el,
  }));
  const ev = new Event(type, { bubbles: true, cancelable: true }) as Event & {
    touches: unknown[];
    changedTouches: unknown[];
  };
  Object.defineProperty(ev, "touches", {
    value: type === "touchend" || type === "touchcancel" ? [] : touches,
  });
  Object.defineProperty(ev, "changedTouches", { value: touches });
  if (target && target !== el) {
    Object.defineProperty(ev, "target", { value: target });
  }
  el.dispatchEvent(ev);
  return ev;
}

describe("computePullDistance", () => {
  it("returns 0 for non-positive deltas and clamps at PULL_MAX_PX", () => {
    expect(computePullDistance(0)).toBe(0);
    expect(computePullDistance(-20)).toBe(0);
    expect(computePullDistance(40)).toBe(20);
    expect(computePullDistance(1000)).toBe(PULL_MAX_PX);
  });
});

describe("shouldIgnorePullStart", () => {
  it("ignores interactive text inputs and allows normal rows", () => {
    const input = document.createElement("input");
    const textarea = document.createElement("textarea");
    const div = document.createElement("div");
    expect(shouldIgnorePullStart(input)).toBe(true);
    expect(shouldIgnorePullStart(textarea)).toBe(true);
    expect(shouldIgnorePullStart(div)).toBe(false);
    expect(shouldIgnorePullStart(null)).toBe(false);
  });
});

describe("usePullToRefresh", () => {
  function mount(opts: {
    enabled?: boolean;
    offline?: boolean;
    scrollTop?: number;
    onRefresh?: () => Promise<boolean>;
  } = {}) {
    const container = document.createElement("div");
    Object.defineProperty(container, "scrollTop", {
      value: opts.scrollTop ?? 0,
      writable: true,
      configurable: true,
    });
    document.body.appendChild(container);
    const onRefresh = opts.onRefresh ?? vi.fn(async () => true);
    const hook = renderHook(
      ({ enabled, offline }) => {
        const ref = useRef<HTMLElement | null>(container);
        return usePullToRefresh({ enabled, containerRef: ref, offline, onRefresh });
      },
      {
        initialProps: {
          enabled: opts.enabled ?? true,
          offline: opts.offline ?? false,
        },
      },
    );
    return {
      container,
      onRefresh,
      result: hook.result,
      rerender: hook.rerender,
      unmount: () => {
        hook.unmount();
        container.remove();
      },
    };
  }

  it("returns to idle when released below threshold", () => {
    const h = mount();
    act(() => {
      dispatchTouch(h.container, "touchstart", [{ clientX: 50, clientY: 100 }]);
      dispatchTouch(h.container, "touchmove", [{ clientX: 50, clientY: 100 + PULL_START_DEADZONE_PX + 40 }]);
    });
    expect(h.result.current.phase).toBe("pulling");
    expect(h.result.current.pullPx).toBe(20);
    expect(h.result.current.pullPx).toBeLessThan(PULL_THRESHOLD_PX);

    act(() => {
      dispatchTouch(h.container, "touchend", [{ clientX: 50, clientY: 148 }]);
    });
    expect(h.result.current).toEqual({ phase: "idle", pullPx: 0, feedback: null });
    expect(h.onRefresh).not.toHaveBeenCalled();
    h.unmount();
  });

  it("triggers onRefresh when released past threshold and holds at least MIN_REFRESH_DURATION_MS", async () => {
    vi.useFakeTimers();
    const h = mount({ onRefresh: vi.fn(async () => true) });
    const pullRaw = PULL_START_DEADZONE_PX + PULL_THRESHOLD_PX * 2 + 10;

    act(() => {
      dispatchTouch(h.container, "touchstart", [{ clientX: 50, clientY: 100 }]);
      dispatchTouch(h.container, "touchmove", [{ clientX: 50, clientY: 100 + pullRaw }]);
    });
    expect(h.result.current.phase).toBe("armed");

    act(() => {
      dispatchTouch(h.container, "touchend", [{ clientX: 50, clientY: 100 + pullRaw }]);
    });
    expect(h.onRefresh).toHaveBeenCalledTimes(1);
    expect(h.result.current).toEqual({
      phase: "refreshing",
      pullPx: REFRESHING_HEIGHT_PX,
      feedback: null,
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(MIN_REFRESH_DURATION_MS - 10);
    });
    expect(h.result.current.phase).toBe("refreshing");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(20);
    });
    expect(h.result.current).toEqual({ phase: "idle", pullPx: 0, feedback: null });
    h.unmount();
  });

  it("shows offline feedback without calling onRefresh when offline", async () => {
    vi.useFakeTimers();
    const h = mount({ offline: true });
    const pullRaw = PULL_START_DEADZONE_PX + PULL_THRESHOLD_PX * 2 + 10;

    act(() => {
      dispatchTouch(h.container, "touchstart", [{ clientX: 50, clientY: 100 }]);
      dispatchTouch(h.container, "touchmove", [{ clientX: 50, clientY: 100 + pullRaw }]);
      dispatchTouch(h.container, "touchend", [{ clientX: 50, clientY: 100 + pullRaw }]);
    });
    expect(h.onRefresh).not.toHaveBeenCalled();
    expect(h.result.current).toEqual({
      phase: "feedback",
      pullPx: REFRESHING_HEIGHT_PX,
      feedback: "offline",
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(FEEDBACK_DURATION_MS);
    });
    expect(h.result.current).toEqual({ phase: "idle", pullPx: 0, feedback: null });
    h.unmount();
  });

  it("shows error feedback when onRefresh resolves false", async () => {
    vi.useFakeTimers();
    const h = mount({ onRefresh: vi.fn(async () => false) });
    const pullRaw = PULL_START_DEADZONE_PX + PULL_THRESHOLD_PX * 2 + 10;

    act(() => {
      dispatchTouch(h.container, "touchstart", [{ clientX: 50, clientY: 100 }]);
      dispatchTouch(h.container, "touchmove", [{ clientX: 50, clientY: 100 + pullRaw }]);
      dispatchTouch(h.container, "touchend", [{ clientX: 50, clientY: 100 + pullRaw }]);
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(MIN_REFRESH_DURATION_MS);
    });
    expect(h.result.current).toEqual({
      phase: "feedback",
      pullPx: REFRESHING_HEIGHT_PX,
      feedback: "error",
    });

    await act(async () => {
      await vi.advanceTimersByTimeAsync(FEEDBACK_DURATION_MS);
    });
    expect(h.result.current).toEqual({ phase: "idle", pullPx: 0, feedback: null });
    h.unmount();
  });

  it("ignores gestures when disabled, scrolled down, horizontal, or started on input", () => {
    const disabled = mount({ enabled: false });
    act(() => {
      dispatchTouch(disabled.container, "touchstart", [{ clientX: 50, clientY: 100 }]);
      dispatchTouch(disabled.container, "touchmove", [{ clientX: 50, clientY: 260 }]);
    });
    expect(disabled.result.current.phase).toBe("idle");
    disabled.unmount();

    const scrolled = mount({ scrollTop: 24 });
    act(() => {
      dispatchTouch(scrolled.container, "touchstart", [{ clientX: 50, clientY: 100 }]);
      dispatchTouch(scrolled.container, "touchmove", [{ clientX: 50, clientY: 260 }]);
    });
    expect(scrolled.result.current.phase).toBe("idle");
    scrolled.unmount();

    const horiz = mount();
    act(() => {
      dispatchTouch(horiz.container, "touchstart", [{ clientX: 50, clientY: 100 }]);
      dispatchTouch(horiz.container, "touchmove", [{ clientX: 120, clientY: 120 }]);
      dispatchTouch(horiz.container, "touchmove", [{ clientX: 120, clientY: 260 }]);
    });
    expect(horiz.result.current.phase).toBe("idle");
    horiz.unmount();

    const onInput = mount();
    const input = document.createElement("input");
    onInput.container.appendChild(input);
    act(() => {
      dispatchTouch(onInput.container, "touchstart", [{ clientX: 50, clientY: 100 }], input);
      dispatchTouch(onInput.container, "touchmove", [{ clientX: 50, clientY: 260 }], input);
    });
    expect(onInput.result.current.phase).toBe("idle");
    onInput.unmount();
  });

  it("prevents re-entry while a refresh is already in flight", async () => {
    vi.useFakeTimers();
    let resolveRefresh!: (ok: boolean) => void;
    const onRefresh = vi.fn(
      () =>
        new Promise<boolean>((resolve) => {
          resolveRefresh = resolve;
        }),
    );
    const h = mount({ onRefresh });
    const pullRaw = PULL_START_DEADZONE_PX + PULL_THRESHOLD_PX * 2 + 10;

    act(() => {
      dispatchTouch(h.container, "touchstart", [{ clientX: 50, clientY: 100 }]);
      dispatchTouch(h.container, "touchmove", [{ clientX: 50, clientY: 100 + pullRaw }]);
      dispatchTouch(h.container, "touchend", [{ clientX: 50, clientY: 100 + pullRaw }]);
    });
    expect(onRefresh).toHaveBeenCalledTimes(1);

    // 刷新中再次下拉被忽略
    act(() => {
      dispatchTouch(h.container, "touchstart", [{ clientX: 50, clientY: 100 }]);
      dispatchTouch(h.container, "touchmove", [{ clientX: 50, clientY: 100 + pullRaw }]);
      dispatchTouch(h.container, "touchend", [{ clientX: 50, clientY: 100 + pullRaw }]);
    });
    expect(onRefresh).toHaveBeenCalledTimes(1);

    resolveRefresh(true);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(MIN_REFRESH_DURATION_MS);
    });
    expect(h.result.current.phase).toBe("idle");
    h.unmount();
  });
});
```

- [ ] **Step 2: 运行测试确认失败（模块尚未创建）**

Run: `cd desktop && npx vitest run src/lib/usePullToRefresh.test.ts`
Expected: FAIL（无法找到 `./usePullToRefresh`）

- [ ] **Step 3: 实现 `desktop/src/lib/usePullToRefresh.ts`**

```ts
import { useEffect, useRef, useState, type RefObject } from "react";

/** 纵向位移超过此值才接管下拉，避免误触点击或干扰 `useLongPress` 起手。 */
export const PULL_START_DEADZONE_PX = 8;
/** 视觉下拉位移达到此值后进入 `armed`（松手即触发刷新）。 */
export const PULL_THRESHOLD_PX = 56;
/** 指示条最大视觉下拉高度。 */
export const PULL_MAX_PX = 88;
/** 阻尼系数：手指移动 2px 对应视觉位移 1px。 */
export const PULL_DAMPING = 0.5;
/** 刷新中与反馈态指示条停靠高度。 */
export const REFRESHING_HEIGHT_PX = 44;
/** 刷新态最短停留时长，避免极快响应导致指示条一闪而过。 */
export const MIN_REFRESH_DURATION_MS = 300;
/** 离线 / 失败提示停留时长。 */
export const FEEDBACK_DURATION_MS = 900;

export type PullPhase = "idle" | "pulling" | "armed" | "refreshing" | "feedback";
export type PullFeedbackKind = "offline" | "error" | null;

export interface PullToRefreshState {
  phase: PullPhase;
  pullPx: number;
  feedback: PullFeedbackKind;
}

export interface UsePullToRefreshOptions {
  /** false 时不注册任何监听且始终保持 idle（桌面端走此分支）。 */
  enabled: boolean;
  /** 会话列表滚动容器 ref。 */
  containerRef: RefObject<HTMLElement | null>;
  /** 当前是否离线 / 未连接。 */
  offline: boolean;
  /**
   * 触发刷新。返回 `true` 表示成功（回弹至 idle）；
   * 返回 `false` 或 reject 表示失败（展示短暂错误提示后回弹）。
   */
  onRefresh: () => Promise<boolean>;
}

const IDLE_STATE: PullToRefreshState = { phase: "idle", pullPx: 0, feedback: null };
const IGNORE_SELECTOR = 'input, textarea, select, [contenteditable="true"]';

/** 计算经过阻尼与上限裁剪后的视觉下拉高度（px）。 */
export function computePullDistance(rawDy: number): number {
  if (rawDy <= 0) return 0;
  return Math.min(PULL_MAX_PX, Math.round(rawDy * PULL_DAMPING));
}

/** 判断触点是否落在文本输入控件内，避免劫持搜索框或行内重命名交互。 */
export function shouldIgnorePullStart(target: EventTarget | null): boolean {
  if (!(target instanceof Element)) return false;
  return target.closest(IGNORE_SELECTOR) !== null;
}

export function usePullToRefresh({
  enabled,
  containerRef,
  offline,
  onRefresh,
}: UsePullToRefreshOptions): PullToRefreshState {
  const [state, setState] = useState<PullToRefreshState>(IDLE_STATE);

  const offlineRef = useRef(offline);
  const onRefreshRef = useRef(onRefresh);
  const phaseRef = useRef<PullPhase>("idle");

  useEffect(() => {
    offlineRef.current = offline;
  }, [offline]);

  useEffect(() => {
    onRefreshRef.current = onRefresh;
  }, [onRefresh]);

  useEffect(() => {
    const container = containerRef.current;
    if (!enabled || !container) {
      phaseRef.current = "idle";
      setState(IDLE_STATE);
      return;
    }

    let cancelled = false;
    let feedbackTimer: number | null = null;
    let gesture: {
      identifier: number;
      startX: number;
      startY: number;
      locked: boolean;
    } | null = null;

    const clearFeedbackTimer = () => {
      if (feedbackTimer !== null) {
        window.clearTimeout(feedbackTimer);
        feedbackTimer = null;
      }
    };

    const updateState = (next: PullToRefreshState) => {
      if (cancelled) return;
      phaseRef.current = next.phase;
      setState(next);
    };

    const scheduleReset = () => {
      clearFeedbackTimer();
      feedbackTimer = window.setTimeout(() => {
        feedbackTimer = null;
        updateState(IDLE_STATE);
      }, FEEDBACK_DURATION_MS);
    };

    const onTouchStart = (e: TouchEvent) => {
      if (phaseRef.current !== "idle") return;
      if (e.touches.length !== 1) return;
      if (container.scrollTop > 0) return;
      if (shouldIgnorePullStart(e.target)) return;
      const t = e.touches[0];
      gesture = {
        identifier: t.identifier,
        startX: t.clientX,
        startY: t.clientY,
        locked: false,
      };
    };

    const onTouchMove = (e: TouchEvent) => {
      if (!gesture) return;
      if (e.touches.length !== 1) {
        gesture = null;
        if (phaseRef.current === "pulling" || phaseRef.current === "armed") {
          updateState(IDLE_STATE);
        }
        return;
      }
      const t = e.touches[0];
      if (t.identifier !== gesture.identifier) return;

      const dx = t.clientX - gesture.startX;
      const dy = t.clientY - gesture.startY;

      if (!gesture.locked) {
        if (container.scrollTop > 0 || dy < 0 || Math.abs(dx) > Math.abs(dy)) {
          gesture = null;
          return;
        }
        if (dy <= PULL_START_DEADZONE_PX) return;
        gesture.locked = true;
      }

      if (e.cancelable) e.preventDefault();
      const pullPx = computePullDistance(dy - PULL_START_DEADZONE_PX);
      const nextPhase: PullPhase = pullPx >= PULL_THRESHOLD_PX ? "armed" : "pulling";
      updateState({ phase: nextPhase, pullPx, feedback: null });
    };

    const onTouchCancel = () => {
      if (!gesture) return;
      gesture = null;
      if (phaseRef.current === "pulling" || phaseRef.current === "armed") {
        updateState(IDLE_STATE);
      }
    };

    const onTouchEnd = () => {
      if (!gesture) return;
      const wasArmed = gesture.locked && phaseRef.current === "armed";
      gesture = null;

      if (!wasArmed) {
        if (phaseRef.current === "pulling") updateState(IDLE_STATE);
        return;
      }

      if (offlineRef.current) {
        updateState({
          phase: "feedback",
          pullPx: REFRESHING_HEIGHT_PX,
          feedback: "offline",
        });
        scheduleReset();
        return;
      }

      updateState({
        phase: "refreshing",
        pullPx: REFRESHING_HEIGHT_PX,
        feedback: null,
      });

      const minDelay = new Promise<void>((resolve) => {
        window.setTimeout(resolve, MIN_REFRESH_DURATION_MS);
      });
      const refreshTask = Promise.resolve()
        .then(() => onRefreshRef.current())
        .catch(() => false);

      void Promise.all([refreshTask, minDelay]).then(([ok]) => {
        if (cancelled) return;
        if (ok) {
          updateState(IDLE_STATE);
        } else {
          updateState({
            phase: "feedback",
            pullPx: REFRESHING_HEIGHT_PX,
            feedback: "error",
          });
          scheduleReset();
        }
      });
    };

    container.addEventListener("touchstart", onTouchStart, { passive: true });
    container.addEventListener("touchmove", onTouchMove, { passive: false });
    container.addEventListener("touchend", onTouchEnd, { passive: true });
    container.addEventListener("touchcancel", onTouchCancel, { passive: true });

    return () => {
      cancelled = true;
      gesture = null;
      clearFeedbackTimer();
      container.removeEventListener("touchstart", onTouchStart);
      container.removeEventListener("touchmove", onTouchMove);
      container.removeEventListener("touchend", onTouchEnd);
      container.removeEventListener("touchcancel", onTouchCancel);
    };
  }, [enabled, containerRef]);

  return state;
}
```

- [ ] **Step 4: 运行单元测试确认全绿**

Run: `cd desktop && npx vitest run src/lib/usePullToRefresh.test.ts`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add desktop/src/lib/usePullToRefresh.ts desktop/src/lib/usePullToRefresh.test.ts
git commit -m "feat(desktop): add usePullToRefresh hook for mobile scroll containers"
```

---

### Task 3: 在 `ThreadSidebar` 与 `MainLayout` 接入下拉刷新

**Files:**
- Modify: `desktop/src/components/ThreadSidebar.tsx:294-390, 585-605, 2705-2720`
- Modify: `desktop/src/components/MainLayout.tsx:780-818`
- Modify: `desktop/src/components/ThreadSidebar.test.tsx`

**Interfaces:**
- Consumes: `usePullToRefresh`, `type PullToRefreshState` from `../lib/usePullToRefresh`; `useSpinPhase` from `../lib/useSpinPhase`; `supportsWaapi` from `../lib/spinPhase`; `prefersReducedMotion` from `../lib/prefersReducedMotion`; `sidebar.pullToRefresh` / `sidebar.releaseToRefresh` / `sidebar.refreshing` / `sidebar.refreshOffline` / `sidebar.refreshFailed` i18n keys.
- Produces: `ThreadSidebar` optional props `onRefresh?: () => Promise<boolean>` and `refreshOffline?: boolean`, plus `[data-pull-refresh-indicator]` UI inside mobile scroll container.

- [ ] **Step 1: 在 `desktop/src/components/ThreadSidebar.test.tsx` 末尾新增 3 条集成用例**

在 `desktop/src/components/ThreadSidebar.test.tsx` 顶部引入 `PULL_START_DEADZONE_PX`, `PULL_THRESHOLD_PX`, `MIN_REFRESH_DURATION_MS`（来自 `../lib/usePullToRefresh`），并在文件末尾新增：

```tsx
describe("mobile pull-to-refresh", () => {
  function fireTouch(
    el: HTMLElement,
    type: "touchstart" | "touchmove" | "touchend",
    clientY: number,
  ) {
    const touch = { clientX: 50, clientY, identifier: 0, target: el };
    const ev = new Event(type, { bubbles: true, cancelable: true }) as Event & {
      touches: unknown[];
      changedTouches: unknown[];
    };
    Object.defineProperty(ev, "touches", { value: type === "touchend" ? [] : [touch] });
    Object.defineProperty(ev, "changedTouches", { value: [touch] });
    el.dispatchEvent(ev);
  }

  it("does not render indicator on desktop", () => {
    const { container } = render(
      <ThreadSidebar {...sidebarProps({ isMobile: false, onRefresh: vi.fn(async () => true) })} />,
    );
    expect(container.querySelector("[data-pull-refresh-indicator]")).toBeNull();
  });

  it("triggers onRefresh when pulled past threshold on mobile", async () => {
    vi.useFakeTimers();
    const onRefresh = vi.fn(async () => true);
    const { container } = render(
      <ThreadSidebar {...sidebarProps({ isMobile: true, onRefresh, refreshOffline: false })} />,
    );
    const indicator = container.querySelector<HTMLElement>("[data-pull-refresh-indicator]");
    expect(indicator).not.toBeNull();
    const scroller = indicator!.parentElement as HTMLElement;
    const pullRaw = PULL_START_DEADZONE_PX + PULL_THRESHOLD_PX * 2 + 12;

    act(() => {
      fireTouch(scroller, "touchstart", 100);
      fireTouch(scroller, "touchmove", 100 + pullRaw);
    });
    expect(indicator!.getAttribute("data-phase")).toBe("armed");

    act(() => {
      fireTouch(scroller, "touchend", 100 + pullRaw);
    });
    expect(onRefresh).toHaveBeenCalledTimes(1);
    expect(indicator!.getAttribute("data-phase")).toBe("refreshing");

    await act(async () => {
      await vi.advanceTimersByTimeAsync(MIN_REFRESH_DURATION_MS);
    });
    expect(indicator!.getAttribute("data-phase")).toBe("idle");
  });

  it("shows offline feedback without calling onRefresh when refreshOffline is true", () => {
    const onRefresh = vi.fn(async () => true);
    const { container } = render(
      <ThreadSidebar {...sidebarProps({ isMobile: true, onRefresh, refreshOffline: true })} />,
    );
    const indicator = container.querySelector<HTMLElement>("[data-pull-refresh-indicator]");
    const scroller = indicator!.parentElement as HTMLElement;
    const pullRaw = PULL_START_DEADZONE_PX + PULL_THRESHOLD_PX * 2 + 12;

    act(() => {
      fireTouch(scroller, "touchstart", 100);
      fireTouch(scroller, "touchmove", 100 + pullRaw);
      fireTouch(scroller, "touchend", 100 + pullRaw);
    });
    expect(onRefresh).not.toHaveBeenCalled();
    expect(indicator!.getAttribute("data-phase")).toBe("feedback");
  });
});
```

- [ ] **Step 2: 运行新增组件测试确认失败**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "mobile pull-to-refresh"`
Expected: FAIL（`onRefresh` / `[data-pull-refresh-indicator]` 尚未实现）

- [ ] **Step 3: 在 `desktop/src/components/ThreadSidebar.tsx` 实现 `PullRefreshIndicator` 并接入 `usePullToRefresh`**

1. 顶部新增导入：
   ```ts
   import { usePullToRefresh, type PullToRefreshState } from "../lib/usePullToRefresh";
   ```
2. 在 `ThreadSidebar` 上方新增内部展示组件 `PullRefreshIndicator`：
   ```tsx
   function PullRefreshIndicator({ state }: { state: PullToRefreshState }) {
     const { t } = useI18n();
     const spinnerRef = useRef<HTMLSpanElement>(null);
     const spinning = state.phase === "refreshing";
     useSpinPhase(spinnerRef, spinning);
     const cssFallback = !supportsWaapi();
     const animateHeight =
       !prefersReducedMotion() &&
       (state.phase === "idle" || state.phase === "refreshing" || state.phase === "feedback");

     let label = "";
     if (state.phase === "pulling") label = t("sidebar.pullToRefresh");
     else if (state.phase === "armed") label = t("sidebar.releaseToRefresh");
     else if (state.phase === "refreshing") label = t("sidebar.refreshing");
     else if (state.phase === "feedback") {
       label =
         state.feedback === "offline"
           ? t("sidebar.refreshOffline")
           : t("sidebar.refreshFailed");
     }

     return (
       <div
         data-pull-refresh-indicator=""
         data-phase={state.phase}
         role="status"
         aria-live="polite"
         style={{ height: state.pullPx }}
         className={`flex items-center justify-center gap-1.5 overflow-hidden text-xs text-fg-subtle select-none ${
           animateHeight ? "transition-[height] duration-200 ease-out" : ""
         }`}
       >
         {state.phase === "refreshing" ? (
           <span
             ref={spinnerRef}
             aria-hidden="true"
             className={`shrink-0 rounded-full ${cssFallback ? "animate-spin" : ""} size-3 border-2 border-line-strong border-t-fg`}
           />
         ) : state.phase === "pulling" || state.phase === "armed" ? (
           <svg
             viewBox="0 0 16 16"
             aria-hidden="true"
             fill="currentColor"
             className={`size-3.5 shrink-0 transition-transform duration-150 ${
               state.phase === "armed" ? "rotate-180" : ""
             }`}
           >
             <path d="M8 2.5a.75.75 0 0 1 .75.75v7.69l2.72-2.72a.75.75 0 1 1 1.06 1.06l-4 4a.75.75 0 0 1-1.06 0l-4-4a.75.75 0 1 1 1.06-1.06l2.72 2.72V3.25A.75.75 0 0 1 8 2.5Z" />
           </svg>
         ) : null}
         {label !== "" && <span>{label}</span>}
       </div>
     );
   }
   ```
3. `ThreadSidebar` props 解构与类型中新增：
   ```ts
   onRefresh,
   refreshOffline = false,
   ```
   对应类型：
   ```ts
   /** 移动端下拉刷新回调；返回 true 表示成功，false 表示失败。 */
   onRefresh?: () => Promise<boolean>;
   /** 移动端下拉刷新时的离线标记；为 true 时不触发 onRefresh 并短暂提示未连接。 */
   refreshOffline?: boolean;
   ```
4. 在 `scrollRef` 定义之后调用 `usePullToRefresh`：
   ```ts
   const pullRefreshEnabled = isMobile && Boolean(onRefresh);
   const noopRefresh = useCallback(async () => true, []);
   const pullRefresh = usePullToRefresh({
     enabled: pullRefreshEnabled,
     containerRef: scrollRef,
     offline: refreshOffline,
     onRefresh: onRefresh ?? noopRefresh,
   });
   ```
5. 在 `<div ref={scrollRef} className="flex-1 overflow-y-auto">` 内部最顶部渲染：
   ```tsx
   {pullRefreshEnabled && <PullRefreshIndicator state={pullRefresh} />}
   ```

- [ ] **Step 4: 在 `desktop/src/components/MainLayout.tsx` 向 `ThreadSidebar` 传入 `onRefresh` 与 `refreshOffline`**

在 `MainLayout.tsx` 的 `<ThreadSidebar ... />` props 中新增：

```tsx
refreshOffline={offline}
onRefresh={
  isMobile
    ? async () => {
        const [threads] = await Promise.all([
          sess.refreshThreads(),
          sess.refreshWorkspaces(),
          refreshKanbanAdded().catch(() => null),
        ]);
        return threads !== null;
      }
    : undefined
}
```

- [ ] **Step 5: 运行组件测试与全量前端测试**

Run: `cd desktop && npx vitest run src/components/ThreadSidebar.test.tsx -t "mobile pull-to-refresh" && npm test && npm run build`
Expected: PASS（新增测试与全部前端测试通过，Vite 构建通过）

- [ ] **Step 6: Commit**

```bash
git add desktop/src/components/ThreadSidebar.tsx desktop/src/components/MainLayout.tsx desktop/src/components/ThreadSidebar.test.tsx
git commit -m "feat(desktop): add pull-to-refresh to mobile ThreadSidebar"
```

---

### Task 4: 更新项目进度文档与最终 CI 验收

**Files:**
- Modify: `docs/project-management/desktop-ui.md`（或对应模块文件）
- Modify: `docs/project-management/README.md`

**Interfaces:**
- Consumes: 前 3 个任务完成的全部代码与测试。
- Produces: 同步更新的项目进度记录与全绿 `just ci` 验证结果。

- [ ] **Step 1: 在 `docs/project-management/` 登记本需求为 `[x]` 并同步 `README.md` 计数**

在对应模块文件追加条目，附可验证判据（`desktop/src/lib/usePullToRefresh.ts`、`desktop/src/components/ThreadSidebar.tsx`、`desktop/src/components/MainLayout.tsx`、`cd desktop && npm test`），并同步更新 `docs/project-management/README.md` 完成数与总数。

- [ ] **Step 2: 运行格式化与完整 CI**

Run: `cd yi-agent-rs && cargo fmt --all && just ci`
Expected: PASS（全绿，无警告/失败）

- [ ] **Step 3: Commit**

```bash
git add docs/project-management/
git commit -m "docs(pm): record mobile sidebar pull-to-refresh completion"
```
