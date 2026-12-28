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
 * 物理摄像头刘海是纯黑硬件，岛一旦变亮，中间那块刘海占位就会露出一条白色
 * 断层。不同入口（缓存 / 对账 / 单值应用）都必须把主题钉死在 dark：这里用
 * 一张表覆盖每条路径，再各留一条行为用例验证非主题语义。
 */
const THEME_FORCING_ENTRIES: Array<{ label: string; arrange: () => void }> = [
  {
    label: "applyCachedAppearance with a cached light theme",
    arrange: () => {
      localStorage.setItem(THEME_STORAGE_KEY, "light");
      applyCachedAppearance();
    },
  },
  {
    label: "applyCachedAppearance with nothing cached",
    arrange: () => applyCachedAppearance(),
  },
  {
    label: "applyCachedAppearance with a corrupt cached theme",
    arrange: () => {
      localStorage.setItem(THEME_STORAGE_KEY, "purple");
      applyCachedAppearance();
    },
  },
  {
    label: "reconcileAppearance after the theme was mutated to light",
    arrange: () => {
      // `storage` 事件在跨 WebView 时不保证派发，这条对账是兜底。
      document.documentElement.dataset.theme = "light";
      localStorage.setItem(THEME_STORAGE_KEY, "light");
      reconcileAppearance();
    },
  },
  {
    label: "reconcileAppearance when the theme is missing altogether",
    arrange: () => reconcileAppearance(),
  },
  {
    label: "reconcileAppearance after the cache entry disappears",
    arrange: () => {
      // 用户清掉缓存/退出登录后，浮窗必须自己回到默认，而不是停在亮色。
      document.documentElement.dataset.theme = "light";
      localStorage.removeItem(THEME_STORAGE_KEY);
      reconcileAppearance();
    },
  },
  {
    label: "applyThemeValue with null",
    arrange: () => applyThemeValue(null),
  },
  {
    label: "applyThemeValue with light",
    arrange: () => applyThemeValue("light"),
  },
  {
    label: "applyThemeValue with dark",
    arrange: () => applyThemeValue("dark"),
  },
];

describe("theme is pinned to dark from every entry point", () => {
  it("stays dark from every entry point", () => {
    for (const { label, arrange } of THEME_FORCING_ENTRIES) {
      localStorage.clear();
      delete document.documentElement.dataset.theme;
      delete document.documentElement.dataset.fontScale;
      arrange();
      expect(theme(), label).toBe("dark");
    }
  });
});

describe("applyCachedAppearance font scale", () => {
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

describe("reconcileAppearance behaviour", () => {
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
});

describe("applyFontScaleValue", () => {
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
