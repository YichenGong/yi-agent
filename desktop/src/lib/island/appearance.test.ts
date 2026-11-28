/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { FONT_SCALE_STORAGE_KEY } from "../fontScale";
import { SYSTEM_LIGHT_QUERY, THEME_STORAGE_KEY } from "../theme";
import {
  applyCachedAppearance,
  applyFontScaleValue,
  applyThemeValue,
  reconcileAppearance,
  watchAppearance,
} from "./appearance";

/** `data-theme` 在 jsdom 里就是 dataset 上的一个字符串。 */
const theme = () => document.documentElement.dataset.theme;
const scale = () => document.documentElement.dataset.fontScale;

beforeEach(() => {
  localStorage.clear();
  delete document.documentElement.dataset.theme;
  delete document.documentElement.dataset.fontScale;
});

afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
  delete document.documentElement.dataset.theme;
});

/** 一个可手动触发 change 的 `matchMedia` 替身（浮窗也要跟随系统）。 */
function systemAppearance(initiallyLight: boolean) {
  const listeners = new Set<(event: { matches: boolean }) => void>();
  let light = initiallyLight;
  const matchMedia = (query: string) => ({
    get matches() {
      return query === SYSTEM_LIGHT_QUERY ? light : false;
    },
    media: query,
    addEventListener: (_: string, cb: (event: { matches: boolean }) => void) => {
      listeners.add(cb);
    },
    removeEventListener: (_: string, cb: (event: { matches: boolean }) => void) => {
      listeners.delete(cb);
    },
  });
  return {
    matchMedia,
    set(lightNow: boolean) {
      light = lightNow;
      for (const cb of [...listeners]) cb({ matches: lightNow });
    },
    get listenerCount() {
      return listeners.size;
    },
  };
}

describe("applyCachedAppearance", () => {
  it("applies a cached light theme", () => {
    localStorage.setItem(THEME_STORAGE_KEY, "light");
    applyCachedAppearance();
    expect(theme()).toBe("light");
  });

  it("treats a corrupt theme value as dark rather than leaving it unset", () => {
    // 岛的底色是 `bg-panel`，未设主题时 CSS 变量取默认深色，但显式写下来
    // 才能和主窗口的行为对齐（主窗口的坏值也停在深色）。
    localStorage.setItem(THEME_STORAGE_KEY, "purple");
    applyCachedAppearance();
    expect(theme()).toBe("dark");
  });

  it("applies a cached font scale", () => {
    localStorage.setItem(FONT_SCALE_STORAGE_KEY, "large");
    applyCachedAppearance();
    expect(scale()).toBe("large");
  });

  it("leaves the font scale unset when the cache holds an unknown value", () => {
    // 未知档位不覆盖：`index.css` 的 `--font-scale: 1` 就是标准档，显式写一个
    // 猜出来的档位会让字号跳一下。
    localStorage.setItem(FONT_SCALE_STORAGE_KEY, "huge");
    applyCachedAppearance();
    expect(scale()).toBeUndefined();
  });
});

describe("watchAppearance", () => {
  it("follows a theme change made by the main window", () => {
    applyCachedAppearance();
    expect(theme()).toBe("dark");
    const stop = watchAppearance();
    window.dispatchEvent(
      new StorageEvent("storage", { key: THEME_STORAGE_KEY, newValue: "light" }),
    );
    expect(theme()).toBe("light");
    stop();
  });

  it("follows a font scale change made by the main window", () => {
    const stop = watchAppearance();
    window.dispatchEvent(
      new StorageEvent("storage", { key: FONT_SCALE_STORAGE_KEY, newValue: "small" }),
    );
    expect(scale()).toBe("small");
    stop();
  });

  it("re-reads everything when the whole storage is cleared", () => {
    localStorage.setItem(THEME_STORAGE_KEY, "light");
    const stop = watchAppearance();
    localStorage.clear();
    // key === null 表示被清空：按默认值重读，主题回到深色。
    window.dispatchEvent(new StorageEvent("storage", { key: null }));
    expect(theme()).toBe("dark");
    stop();
  });

  it("stops listening after the returned unsubscribe runs", () => {
    const stop = watchAppearance();
    stop();
    window.dispatchEvent(
      new StorageEvent("storage", { key: THEME_STORAGE_KEY, newValue: "light" }),
    );
    expect(theme()).toBeUndefined();
  });

  it("ignores unrelated keys", () => {
    const stop = watchAppearance();
    window.dispatchEvent(
      new StorageEvent("storage", { key: "something.else", newValue: "light" }),
    );
    expect(theme()).toBeUndefined();
    stop();
  });
});

describe("reconcileAppearance", () => {
  it("corrects a theme the island missed", () => {
    // `storage` 事件在跨 WebView 时不保证派发，这条对账是兜底。
    localStorage.setItem(THEME_STORAGE_KEY, "light");
    document.documentElement.dataset.theme = "dark";
    reconcileAppearance();
    expect(theme()).toBe("light");
  });

  it("corrects a font scale the island missed", () => {
    localStorage.setItem(FONT_SCALE_STORAGE_KEY, "large");
    reconcileAppearance();
    expect(scale()).toBe("large");
  });

  it("leaves the scale alone when the cache has no usable value", () => {
    document.documentElement.dataset.fontScale = "small";
    localStorage.setItem(FONT_SCALE_STORAGE_KEY, "huge");
    reconcileAppearance();
    expect(scale()).toBe("small");
  });

  it("is idempotent across repeated ticks", () => {
    localStorage.setItem(THEME_STORAGE_KEY, "light");
    localStorage.setItem(FONT_SCALE_STORAGE_KEY, "large");
    reconcileAppearance();
    const first = [theme(), scale()];
    reconcileAppearance();
    reconcileAppearance();
    expect([theme(), scale()]).toEqual(first);
  });

  it("falls back to dark when the cache entry disappears", () => {
    // 用户清掉缓存/退出登录后，浮窗必须自己回到默认，而不是停在亮色。
    document.documentElement.dataset.theme = "light";
    localStorage.removeItem(THEME_STORAGE_KEY);
    reconcileAppearance();
    expect(theme()).toBe("dark");
  });
});

describe("single-value appliers", () => {
  it("falls back to the dark default when auto meets an unreadable system", () => {
    // `null` 现在解析成 `auto`，而 jsdom 没有 `matchMedia`，于是落到兜底深色。
    // 断言的是「兜底值仍是深色」，而不是「null 就是深色」——后者是旧语义。
    applyThemeValue(null);
    expect(theme()).toBe("dark");
  });

  it("renders light for a null preference when auto meets a light system", () => {
    // 反证上一条不是巧合：同一个 null 在浅色系统下必须变浅。
    vi.stubGlobal("matchMedia", systemAppearance(true).matchMedia);
    applyThemeValue(null);
    expect(theme()).toBe("light");
  });

  it("does not clear the scale on an unknown value", () => {
    applyFontScaleValue("large");
    expect(scale()).toBe("large");
    applyFontScaleValue("nonsense");
    expect(scale()).toBe("large");
  });
});

/**
 * 「跟随系统」在浮窗上的表现。
 *
 * 浮窗是独立 WebView，拿不到主窗口的状态，只认 localStorage + 系统外观。若它不
 * 跟随，用户会看到「主窗口浅了、浮窗还是黑的」——这正是外观同步要防的那类错位。
 */
describe("appearance under the auto preference", () => {
  it("renders light on first paint when auto meets a light system", () => {
    vi.stubGlobal("matchMedia", systemAppearance(true).matchMedia);
    localStorage.setItem(THEME_STORAGE_KEY, "auto");
    applyCachedAppearance();
    expect(theme()).toBe("light");
  });

  it("renders dark on first paint when auto meets a dark system", () => {
    vi.stubGlobal("matchMedia", systemAppearance(false).matchMedia);
    localStorage.setItem(THEME_STORAGE_KEY, "auto");
    applyCachedAppearance();
    expect(theme()).toBe("dark");
  });

  it("treats a missing cache entry as auto and follows the system", () => {
    vi.stubGlobal("matchMedia", systemAppearance(true).matchMedia);
    applyCachedAppearance();
    expect(theme()).toBe("light");
  });

  it("resolves an explicit dark/light cache without consulting the system", () => {
    vi.stubGlobal("matchMedia", systemAppearance(true).matchMedia);
    localStorage.setItem(THEME_STORAGE_KEY, "dark");
    applyCachedAppearance();
    expect(theme()).toBe("dark");

    localStorage.setItem(THEME_STORAGE_KEY, "light");
    vi.stubGlobal("matchMedia", systemAppearance(false).matchMedia);
    applyCachedAppearance();
    expect(theme()).toBe("light");
  });

  it("follows live system changes while the preference is auto, until stopped", () => {
    const system = systemAppearance(false);
    vi.stubGlobal("matchMedia", system.matchMedia);
    localStorage.setItem(THEME_STORAGE_KEY, "auto");
    applyCachedAppearance();
    expect(theme()).toBe("dark");

    const stop = watchAppearance();
    system.set(true);
    expect(theme()).toBe("light");
    system.set(false);
    expect(theme()).toBe("dark");

    stop();
    expect(system.listenerCount).toBe(0);
    system.set(true);
    expect(theme()).toBe("dark");
  });

  it("reconciles to the current system appearance when the cache says auto", () => {
    vi.stubGlobal("matchMedia", systemAppearance(true).matchMedia);
    localStorage.setItem(THEME_STORAGE_KEY, "auto");
    document.documentElement.dataset.theme = "dark";
    reconcileAppearance();
    expect(theme()).toBe("light");
  });

  it("resolves auto in the single-value applier too", () => {
    vi.stubGlobal("matchMedia", systemAppearance(true).matchMedia);
    applyThemeValue("auto");
    expect(theme()).toBe("light");
  });
});
