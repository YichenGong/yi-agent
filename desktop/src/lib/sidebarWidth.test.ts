/** @vitest-environment jsdom */
import { describe, it, expect, afterEach } from "vitest";
import {
  DEFAULT_SIDEBAR_WIDTH,
  MIN_SIDEBAR_WIDTH,
  MAX_SIDEBAR_WIDTH,
  SIDEBAR_WIDTH_STORAGE_KEY,
  clampSidebarWidth,
  loadSidebarWidth,
  saveSidebarWidth,
} from "./sidebarWidth";

afterEach(() => localStorage.clear());

describe("clampSidebarWidth", () => {
  it("clamps and falls back for non-finite input", () => {
    const cases: Array<[string, number, number]> = [
      ["returns an in-range value unchanged", 300, 300],
      ["clamps below MIN up to MIN", 10, MIN_SIDEBAR_WIDTH],
      ["clamps above MAX down to MAX", 9999, MAX_SIDEBAR_WIDTH],
      ["falls back to the default for NaN", NaN, DEFAULT_SIDEBAR_WIDTH],
      ["falls back to the default for Infinity", Infinity, DEFAULT_SIDEBAR_WIDTH],
      ["falls back to the default for -Infinity", -Infinity, DEFAULT_SIDEBAR_WIDTH],
    ];
    for (const [label, input, expected] of cases) {
      expect(clampSidebarWidth(input), label).toBe(expected);
    }
  });
});

describe("loadSidebarWidth / saveSidebarWidth", () => {
  it("returns the default when nothing is stored", () => {
    expect(loadSidebarWidth()).toBe(DEFAULT_SIDEBAR_WIDTH);
  });

  it("returns the default for a corrupt stored value", () => {
    localStorage.setItem(SIDEBAR_WIDTH_STORAGE_KEY, "abc");
    expect(loadSidebarWidth()).toBe(DEFAULT_SIDEBAR_WIDTH);
    localStorage.setItem(SIDEBAR_WIDTH_STORAGE_KEY, "");
    expect(loadSidebarWidth()).toBe(DEFAULT_SIDEBAR_WIDTH);
  });

  it("clamps an out-of-range stored value", () => {
    localStorage.setItem(SIDEBAR_WIDTH_STORAGE_KEY, "9999");
    expect(loadSidebarWidth()).toBe(MAX_SIDEBAR_WIDTH);
  });

  it("round-trips a saved value", () => {
    saveSidebarWidth(300);
    expect(loadSidebarWidth()).toBe(300);
    expect(localStorage.getItem(SIDEBAR_WIDTH_STORAGE_KEY)).toBe("300");
  });

  it("clamps before saving", () => {
    saveSidebarWidth(1);
    expect(localStorage.getItem(SIDEBAR_WIDTH_STORAGE_KEY)).toBe(String(MIN_SIDEBAR_WIDTH));
  });
});
