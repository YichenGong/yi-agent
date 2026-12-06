/** @vitest-environment jsdom */
import { afterEach, describe, expect, it } from "vitest";
import {
  LANGUAGE_STORAGE_KEY,
  applyLanguage,
  parseLanguage,
  readCachedLanguage,
  resolveLanguage,
} from "./language";

describe("language", () => {
  afterEach(() => {
    localStorage.removeItem(LANGUAGE_STORAGE_KEY);
    document.documentElement.lang = "";
  });

  it("parses canonical values case-insensitively and falls back to auto", () => {
    expect(parseLanguage("auto")).toBe("auto");
    expect(parseLanguage("zh-CN")).toBe("zh-CN");
    expect(parseLanguage("  ZH-cn ")).toBe("zh-CN");
    expect(parseLanguage("en")).toBe("en");
    expect(parseLanguage("EN")).toBe("en");
    expect(parseLanguage("fr")).toBe("auto");
    expect(parseLanguage(null)).toBe("auto");
    expect(parseLanguage(123)).toBe("auto");
  });

  it("resolves explicit locales and auto from navigator languages", () => {
    expect(resolveLanguage("zh-CN", ["en-US"])).toBe("zh-CN");
    expect(resolveLanguage("en", ["zh-CN"])).toBe("en");
    expect(resolveLanguage("auto", ["zh-Hans-CN", "en-US"])).toBe("zh-CN");
    expect(resolveLanguage("auto", ["zh-TW"])).toBe("zh-CN");
    expect(resolveLanguage("auto", ["en-US", "zh-CN"])).toBe("en");
    expect(resolveLanguage("auto", ["ja-JP"])).toBe("en");
    expect(resolveLanguage("auto", [])).toBe("zh-CN");
  });

  it("applies lang attribute and caches raw preference", () => {
    const locale = applyLanguage("en");
    expect(locale).toBe("en");
    expect(document.documentElement.lang).toBe("en");
    expect(readCachedLanguage()).toBe("en");
  });
});
