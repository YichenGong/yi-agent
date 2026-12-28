/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, renderHook } from "@testing-library/react";
import { detectMobile, lockZoom, useIsMobile } from "./useIsMobile";

describe("detectMobile", () => {
  it("decides mobile from iOS flag and viewport narrowness", () => {
    const cases: Array<[string, boolean, boolean, boolean]> = [
      ["is false on a wide desktop browser", false, false, false],
      ["is true on a narrow viewport (drawer layout)", false, true, true],
      ["is true on iOS even on a wide viewport", true, false, true],
    ];
    for (const [label, ios, narrow, expected] of cases) {
      expect(detectMobile(ios, narrow), label).toBe(expected);
    }
  });
});

const IPHONE_UA =
  "Mozilla/5.0 (iPhone; CPU iPhone OS 17_0 like Mac OS X) AppleWebKit/605.1.15";

// jsdom 没有 `matchMedia`；按 `(max-width: 767px)` 的结果装一个可驱动的假实现。
const originalMatchMedia = window.matchMedia;

function installMatchMedia(initial: boolean) {
  const listeners = new Set<(event: { matches: boolean }) => void>();
  let current = initial;
  const mql = {
    get matches() {
      return current;
    },
    media: "(max-width: 767px)",
    addEventListener: (_type: string, cb: (event: { matches: boolean }) => void) => {
      listeners.add(cb);
    },
    removeEventListener: (_type: string, cb: (event: { matches: boolean }) => void) => {
      listeners.delete(cb);
    },
  };
  Object.defineProperty(window, "matchMedia", {
    configurable: true,
    writable: true,
    value: () => mql,
  });
  return {
    set(next: boolean) {
      current = next;
      for (const cb of listeners) cb({ matches: next });
    },
  };
}

describe("useIsMobile", () => {
  beforeEach(() => {
    document.head.innerHTML =
      '<meta name="viewport" content="width=device-width, initial-scale=1.0, viewport-fit=cover" />';
    document.documentElement.removeAttribute("data-mobile");
  });

  afterEach(() => {
    vi.restoreAllMocks();
    Object.defineProperty(window, "matchMedia", {
      configurable: true,
      writable: true,
      value: originalMatchMedia,
    });
  });

  const viewportMeta = () => document.querySelector('meta[name="viewport"]')!.getAttribute("content")!;

  it("stays in the desktop layout on a wide browser viewport", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Macintosh)");
    installMatchMedia(false);
    const { result } = renderHook(() => useIsMobile());
    expect(result.current).toBe(false);
    expect(document.documentElement.dataset.mobile).toBe("false");
    // 浏览器缩放手势不是手机问题，桌面浏览器绝不锁缩放。
    expect(viewportMeta()).not.toContain("maximum-scale");
  });

  it("switches to the drawer layout when the viewport becomes narrow", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue("Mozilla/5.0 (Macintosh)");
    const media = installMatchMedia(false);
    const { result } = renderHook(() => useIsMobile());
    expect(result.current).toBe(false);

    act(() => media.set(true));
    expect(result.current).toBe(true);
    expect(document.documentElement.dataset.mobile).toBe("true");
    expect(viewportMeta()).not.toContain("maximum-scale");

    act(() => media.set(false));
    expect(result.current).toBe(false);
    expect(document.documentElement.dataset.mobile).toBe("false");
  });

  it("is mobile on iOS even when the viewport is wide, and locks zoom", () => {
    vi.spyOn(window.navigator, "userAgent", "get").mockReturnValue(IPHONE_UA);
    installMatchMedia(false);
    const { result } = renderHook(() => useIsMobile());
    expect(result.current).toBe(true);
    expect(document.documentElement.dataset.mobile).toBe("true");
    expect(viewportMeta()).toContain("maximum-scale=1");
  });
});

/**
 * 手机端禁止缩放。
 *
 * WKWebView 默认允许双指缩放；一旦放大，页面就不再贴合屏幕，之后每次滚动都变成
 * 两轴平移（用户报的「缩放之后就需要拖拽」）。CSS 没有任何属性可以关掉用户缩放，
 * viewport meta 是唯一的开关；这里**原地补写**它，而不是整体重写——`width` 与
 * `viewport-fit` 是布局依赖的既有声明，丢掉它们会连带弄坏安全区。
 */
describe("lockZoom", () => {
  const meta = () => document.querySelector('meta[name="viewport"]');

  beforeEach(() => {
    document.head.innerHTML =
      '<meta name="viewport" content="width=device-width, initial-scale=1.0, viewport-fit=cover" />';
  });

  it("pins the scale so pinch-zoom is refused", () => {
    lockZoom(document);
    const content = meta()!.getAttribute("content")!;
    expect(content).toMatch(/maximum-scale=1/);
    expect(content).toMatch(/user-scalable=no/);
  });

  it("keeps the width and safe-area declarations the layout depends on", () => {
    lockZoom(document);
    const content = meta()!.getAttribute("content")!;
    expect(content).toMatch(/width=device-width/);
    expect(content).toMatch(/viewport-fit=cover/);
  });

  it("replaces a zoom-permitting directive instead of adding a rival one", () => {
    document.head.innerHTML =
      '<meta name="viewport" content="width=device-width, initial-scale=1.0, maximum-scale=5, user-scalable=yes" />';
    lockZoom(document);
    const content = meta()!.getAttribute("content")!;
    // 两个互相矛盾的声明谁生效取决于解析器，必须把旧的清掉。
    expect(content).not.toMatch(/maximum-scale=5/);
    expect(content).not.toMatch(/user-scalable=yes/);
    expect(content).toMatch(/maximum-scale=1/);
  });

  it("is idempotent: repeat calls neither duplicate nor reshuffle the directive", () => {
    lockZoom(document);
    const once = meta()!.getAttribute("content")!;
    lockZoom(document);
    expect(document.querySelectorAll('meta[name="viewport"]')).toHaveLength(1);
    expect(meta()!.getAttribute("content")).toBe(once);
    expect(once.match(/maximum-scale=1/g)).toHaveLength(1);
    expect(once.match(/user-scalable=no/g)).toHaveLength(1);
  });

  it("is a no-op when the document has no viewport meta", () => {
    document.head.innerHTML = "";
    expect(() => lockZoom(document)).not.toThrow();
    expect(meta()).toBeNull();
  });
});
