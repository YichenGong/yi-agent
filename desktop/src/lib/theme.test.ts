/** @vitest-environment jsdom */
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  applyTheme,
  parseTheme,
  readCachedTheme,
  resolveTheme,
  SYSTEM_LIGHT_QUERY,
  THEME_STORAGE_KEY,
  watchSystemTheme,
} from "./theme";

/**
 * jsdom 没有 `matchMedia`（实测 `typeof window.matchMedia === "undefined"`）。
 * 凡是要断言「跟随系统」的用例都得自己装上，并在用完后拆掉——否则 `auto`
 * 一律落到兜底深色，断言浅色时看不出差别，测试会变成一条永远成立的空话。
 */
function stubSystemAppearance(light: boolean): void {
  vi.stubGlobal("matchMedia", (query: string) => ({
    matches: query === SYSTEM_LIGHT_QUERY ? light : false,
    media: query,
    addEventListener: () => {},
    removeEventListener: () => {},
  }));
}

afterEach(() => {
  vi.unstubAllGlobals();
  localStorage.clear();
  delete document.documentElement.dataset.theme;
});

describe("parseTheme", () => {
  it("accepts the three states", () => {
    expect(parseTheme("light")).toBe("light");
    expect(parseTheme("dark")).toBe("dark");
    expect(parseTheme("auto")).toBe("auto");
  });

  it("trims and lowercases", () => {
    expect(parseTheme(" LIGHT ")).toBe("light");
    expect(parseTheme(" DARK ")).toBe("dark");
    expect(parseTheme(" AUTO ")).toBe("auto");
  });

  it("falls back to auto for anything unrecognised", () => {
    expect(parseTheme("sepia")).toBe("auto");
    expect(parseTheme("")).toBe("auto");
    expect(parseTheme(undefined)).toBe("auto");
    expect(parseTheme(null)).toBe("auto");
    expect(parseTheme(5)).toBe("auto");
    expect(parseTheme({})).toBe("auto");
  });
});

describe("resolveTheme", () => {
  it("returns an explicit dark or light untouched, ignoring the system", () => {
    stubSystemAppearance(true);
    expect(resolveTheme("dark")).toBe("dark");
    expect(resolveTheme("light")).toBe("light");
    stubSystemAppearance(false);
    expect(resolveTheme("dark")).toBe("dark");
    expect(resolveTheme("light")).toBe("light");
  });

  it("follows a light system appearance when the preference is auto", () => {
    stubSystemAppearance(true);
    expect(resolveTheme("auto")).toBe("light");
  });

  it("follows a dark system appearance when the preference is auto", () => {
    stubSystemAppearance(false);
    expect(resolveTheme("auto")).toBe("dark");
  });

  it("falls back to dark when matchMedia is unavailable", () => {
    // 没有 stub 时 jsdom 就没有 matchMedia，正好是这里要的「受限环境」。
    expect(typeof window.matchMedia).toBe("undefined");
    expect(resolveTheme("auto")).toBe("dark");
  });
});

describe("applyTheme", () => {
  it("renders the resolved palette and caches the raw preference", () => {
    stubSystemAppearance(true);
    applyTheme("auto");
    expect(document.documentElement.dataset.theme).toBe("light");
    // 缓存的是**偏好**而不是解析结果，否则系统一换，下次启动就不跟随了。
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe("auto");
  });

  it("renders dark for auto under a dark system while still caching auto", () => {
    stubSystemAppearance(false);
    applyTheme("auto");
    expect(document.documentElement.dataset.theme).toBe("dark");
    expect(localStorage.getItem(THEME_STORAGE_KEY)).toBe("auto");
  });

  it("never writes a three-state value into data-theme", () => {
    stubSystemAppearance(false);
    applyTheme("auto");
    expect(["dark", "light"]).toContain(document.documentElement.dataset.theme);
  });
});

describe("readCachedTheme", () => {
  it("returns the cached theme, or null when absent", () => {
    expect(readCachedTheme()).toBeNull();
    localStorage.setItem(THEME_STORAGE_KEY, "light");
    expect(readCachedTheme()).toBe("light");
    localStorage.setItem(THEME_STORAGE_KEY, "auto");
    expect(readCachedTheme()).toBe("auto");
  });

  it("treats a junk cache as auto (follow the system)", () => {
    localStorage.setItem(THEME_STORAGE_KEY, "sepia");
    expect(readCachedTheme()).toBe("auto");
  });
});

describe("watchSystemTheme", () => {
  it("reports the new resolved palette on every change, until stopped", () => {
    let handler: ((event: { matches: boolean }) => void) | null = null;
    const remove = vi.fn();
    vi.stubGlobal("matchMedia", (query: string) => ({
      matches: false,
      media: query,
      addEventListener: (_: string, cb: (event: { matches: boolean }) => void) => {
        handler = cb;
      },
      removeEventListener: remove,
    }));

    const seen: string[] = [];
    const stop = watchSystemTheme((resolved) => seen.push(resolved));

    expect(handler).not.toBeNull();
    handler!({ matches: true });
    handler!({ matches: false });
    expect(seen).toEqual(["light", "dark"]);

    stop();
    expect(remove).toHaveBeenCalledTimes(1);
  });

  it("supports the legacy addListener/removeListener API and falls back to mql.matches", () => {
    // 老 WebKit 没有 addEventListener，且回调可能不带 event；两条边界一起钉住。
    let handler: ((event?: { matches: boolean }) => void) | null = null;
    const remove = vi.fn();
    let currentMatches = false;
    vi.stubGlobal("matchMedia", (query: string) => ({
      get matches() {
        return currentMatches;
      },
      media: query,
      addListener: (cb: (event?: { matches: boolean }) => void) => {
        handler = cb;
      },
      removeListener: remove,
    }));

    const seen: string[] = [];
    const stop = watchSystemTheme((resolved) => seen.push(resolved));

    expect(handler).not.toBeNull();
    currentMatches = true;
    handler!();
    handler!({ matches: false });
    expect(seen).toEqual(["light", "dark"]);

    stop();
    expect(remove).toHaveBeenCalledTimes(1);
  });

  it("is a no-op cleanup where matchMedia is unavailable", () => {
    expect(typeof window.matchMedia).toBe("undefined");
    const stop = watchSystemTheme(() => {
      throw new Error("must never fire without matchMedia");
    });
    expect(() => stop()).not.toThrow();
  });
});
