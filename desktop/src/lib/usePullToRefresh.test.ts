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
