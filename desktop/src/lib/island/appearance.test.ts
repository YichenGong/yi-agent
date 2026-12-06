/** @vitest-environment jsdom */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { FONT_SCALE_STORAGE_KEY } from "../fontScale";
import { LANGUAGE_STORAGE_KEY } from "../language";
import { THEME_STORAGE_KEY } from "../theme";
import {
  applyCachedAppearance,
  applyFontScaleValue,
  applyThemeValue,
  readCachedIslandLanguage,
  readCachedIslandLocale,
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
  localStorage.clear();
});

/**
 * 灵动岛固定纯黑，不再跟随主窗口主题（设计文档 §3.1）。
 *
 * 这组用例全部围绕「即使缓存/事件里写着 light，岛也必须是 dark」来写：物理
 * 摄像头刘海是纯黑硬件，岛一旦变亮，中间那块刘海占位就会露出一条白色断层，
 * 观感直接崩掉。所以主题这条路径必须钉死，而不是「大概率是深色」。
 */
describe("applyCachedAppearance", () => {
  it("stays dark even when the cache says light", () => {
    localStorage.setItem(THEME_STORAGE_KEY, "light");
    applyCachedAppearance();
    expect(theme()).toBe("dark");
  });

  it("sets dark explicitly when nothing is cached", () => {
    applyCachedAppearance();
    expect(theme()).toBe("dark");
  });

  it("treats a corrupt theme value as dark rather than leaving it unset", () => {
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
  it("ignores a theme change made by the main window", () => {
    applyCachedAppearance();
    expect(theme()).toBe("dark");
    const stop = watchAppearance();
    window.dispatchEvent(
      new StorageEvent("storage", { key: THEME_STORAGE_KEY, newValue: "light" }),
    );
    expect(theme()).toBe("dark");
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
    // key === null 表示被清空：按默认值重读，主题仍是岛自己的深色。
    window.dispatchEvent(new StorageEvent("storage", { key: null }));
    expect(theme()).toBe("dark");
    stop();
  });

  it("stops listening after the returned unsubscribe runs", () => {
    const stop = watchAppearance();
    stop();
    window.dispatchEvent(
      new StorageEvent("storage", { key: FONT_SCALE_STORAGE_KEY, newValue: "small" }),
    );
    expect(scale()).toBeUndefined();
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
  it("forces dark back when the theme was mutated to light", () => {
    // `storage` 事件在跨 WebView 时不保证派发，这条对账是兜底。
    document.documentElement.dataset.theme = "light";
    localStorage.setItem(THEME_STORAGE_KEY, "light");
    reconcileAppearance();
    expect(theme()).toBe("dark");
  });

  it("sets dark when the theme is missing altogether", () => {
    reconcileAppearance();
    expect(theme()).toBe("dark");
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

  it("does not rewrite an already-dark theme", async () => {
    // 每秒无条件写 dataset 会让属性赋值反复走一遍样式失效判定，先比较再写。
    const seen: string[] = [];
    const root = document.documentElement;
    const observer = new MutationObserver(() => seen.push(theme() ?? ""));
    observer.observe(root, { attributes: true, attributeFilter: ["data-theme"] });
    try {
      reconcileAppearance();
      // MutationObserver 的回调走微任务队列，等一拍才能看到这次的写入。
      await Promise.resolve();
      expect(seen).toEqual(["dark"]);
      reconcileAppearance();
      reconcileAppearance();
      await Promise.resolve();
      expect(seen).toEqual(["dark"]);
    } finally {
      observer.disconnect();
    }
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
  it("treats a null theme as dark", () => {
    applyThemeValue(null);
    expect(theme()).toBe("dark");
  });

  it("pins the theme to dark whatever the incoming value is", () => {
    applyThemeValue("light");
    expect(theme()).toBe("dark");
    applyThemeValue("dark");
    expect(theme()).toBe("dark");
  });

  it("does not clear the scale on an unknown value", () => {
    applyFontScaleValue("large");
    expect(scale()).toBe("large");
    applyFontScaleValue("nonsense");
    expect(scale()).toBe("large");
  });
});

describe("language sync", () => {
  it("reads the cached language preference, defaulting to auto", () => {
    expect(readCachedIslandLanguage()).toBe("auto");
    // 测试环境下 auto 解析为 zh-CN。
    expect(readCachedIslandLocale()).toBe("zh-CN");
    localStorage.setItem(LANGUAGE_STORAGE_KEY, "en");
    expect(readCachedIslandLanguage()).toBe("en");
    expect(readCachedIslandLocale()).toBe("en");
  });

  it("notifies on a storage language change, and only on real change during reconcile", () => {
    const seen: string[] = [];
    const stop = watchAppearance((language) => seen.push(language));

    window.dispatchEvent(new StorageEvent("storage", { key: LANGUAGE_STORAGE_KEY, newValue: "en" }));
    expect(seen).toEqual(["en"]);

    // reconcile 每秒跑：同样的缓存值不该反复回调。
    localStorage.setItem(LANGUAGE_STORAGE_KEY, "en");
    reconcileAppearance((language) => seen.push(language));
    reconcileAppearance((language) => seen.push(language));
    expect(seen).toEqual(["en"]);

    // 缓存真的变了才回调一次。
    localStorage.setItem(LANGUAGE_STORAGE_KEY, "zh-CN");
    reconcileAppearance((language) => seen.push(language));
    reconcileAppearance((language) => seen.push(language));
    expect(seen).toEqual(["en", "zh-CN"]);

    stop();
  });

  it("does not fire a spurious callback on the very first reconcile without a baseline", async () => {
    // `lastSeenLanguage` 是模块级状态，同一文件里前面的用例已经把它写过。
    // 用一个全新的模块实例来复现「浮窗刚加载、还没建立基线」的那一帧。
    vi.resetModules();
    const fresh = await import("./appearance");

    // 不先调 `applyCachedAppearance()`：`lastSeenLanguage` 仍是 null。
    // 「没观测过」不等于「变了」——挂载首帧不该给回调推一次同值。
    const seen: string[] = [];
    fresh.reconcileAppearance((language) => seen.push(language));
    expect(seen).toEqual([]);

    // 基线已建立：此后的真实变化才回调。
    localStorage.setItem(LANGUAGE_STORAGE_KEY, "en");
    fresh.reconcileAppearance((language) => seen.push(language));
    expect(seen).toEqual(["en"]);
  });

  it("treats a cleared localStorage as back to auto", () => {
    const seen: string[] = [];
    applyCachedAppearance(); // 对齐 lastSeenLanguage
    localStorage.setItem(LANGUAGE_STORAGE_KEY, "en");
    reconcileAppearance((language) => seen.push(language));
    expect(seen).toEqual(["en"]);
    localStorage.clear();
    reconcileAppearance((language) => seen.push(language));
    expect(seen).toEqual(["en", "auto"]);
  });
});
