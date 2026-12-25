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
      let refreshTask: Promise<boolean>;
      try {
        refreshTask = Promise.resolve(onRefreshRef.current()).catch(() => false);
      } catch {
        refreshTask = Promise.resolve(false);
      }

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
