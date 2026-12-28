/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, renderHook } from "@testing-library/react";
import { useMobileViewport } from "./useMobileViewport";

type Listener = () => void;

interface FakeVisualViewport {
  height: number;
  listeners: Map<string, Set<Listener>>;
  addEventListener: ReturnType<typeof vi.fn>;
  removeEventListener: ReturnType<typeof vi.fn>;
  emit: (type: string) => void;
  listenerCount: (type: string) => number;
}

function fakeVisualViewport(height: number): FakeVisualViewport {
  const listeners = new Map<string, Set<Listener>>();
  const vv: FakeVisualViewport = {
    height,
    listeners,
    addEventListener: vi.fn((type: string, listener: Listener) => {
      let set = listeners.get(type);
      if (!set) {
        set = new Set();
        listeners.set(type, set);
      }
      set.add(listener);
    }),
    removeEventListener: vi.fn((type: string, listener: Listener) => {
      listeners.get(type)?.delete(listener);
    }),
    emit: (type: string) => {
      for (const listener of [...(listeners.get(type) ?? [])]) listener();
    },
    listenerCount: (type: string) => listeners.get(type)?.size ?? 0,
  };
  return vv;
}

const originalDescriptor = Object.getOwnPropertyDescriptor(window, "visualViewport");

function installVisualViewport(vv: FakeVisualViewport | null): void {
  Object.defineProperty(window, "visualViewport", {
    configurable: true,
    value: vv,
  });
}

afterEach(() => {
  cleanup();
  document.documentElement.style.removeProperty("--mobile-vvh");
  if (originalDescriptor) {
    Object.defineProperty(window, "visualViewport", originalDescriptor);
  } else {
    delete (window as unknown as { visualViewport?: unknown }).visualViewport;
  }
});

describe("useMobileViewport", () => {
  it("sets --mobile-vvh from visualViewport height and updates on resize and scroll", () => {
    const vv = fakeVisualViewport(600);
    installVisualViewport(vv);

    renderHook(() => useMobileViewport(true));

    const root = document.documentElement;
    expect(root.style.getPropertyValue("--mobile-vvh")).toBe("600px");
    expect(vv.listenerCount("resize")).toBe(1);
    expect(vv.listenerCount("scroll")).toBe(1);

    vv.height = 420.4;
    act(() => vv.emit("resize"));
    expect(root.style.getPropertyValue("--mobile-vvh")).toBe("420px");

    vv.height = 350.6;
    act(() => vv.emit("scroll"));
    expect(root.style.getPropertyValue("--mobile-vvh")).toBe("351px");
  });

  it("removes listeners and the CSS variable on unmount", () => {
    const vv = fakeVisualViewport(600);
    installVisualViewport(vv);

    const { unmount } = renderHook(() => useMobileViewport(true));
    const root = document.documentElement;
    expect(root.style.getPropertyValue("--mobile-vvh")).toBe("600px");

    unmount();

    expect(root.style.getPropertyValue("--mobile-vvh")).toBe("");
    expect(vv.listenerCount("resize")).toBe(0);
    expect(vv.listenerCount("scroll")).toBe(0);
    expect(vv.removeEventListener).toHaveBeenCalledTimes(2);
  });

  it("does nothing while disabled and starts/stops when enabled toggles", () => {
    const vv = fakeVisualViewport(600);
    installVisualViewport(vv);

    const { rerender } = renderHook(({ enabled }) => useMobileViewport(enabled), {
      initialProps: { enabled: false },
    });
    const root = document.documentElement;
    expect(root.style.getPropertyValue("--mobile-vvh")).toBe("");
    expect(vv.addEventListener).not.toHaveBeenCalled();

    rerender({ enabled: true });
    expect(root.style.getPropertyValue("--mobile-vvh")).toBe("600px");
    expect(vv.listenerCount("resize")).toBe(1);

    rerender({ enabled: false });
    expect(root.style.getPropertyValue("--mobile-vvh")).toBe("");
    expect(vv.listenerCount("resize")).toBe(0);
  });

  it("is a no-op when visualViewport is unavailable", () => {
    installVisualViewport(null);

    expect(() => renderHook(() => useMobileViewport(true))).not.toThrow();
    expect(document.documentElement.style.getPropertyValue("--mobile-vvh")).toBe("");
  });
});
