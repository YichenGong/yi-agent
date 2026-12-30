/** @vitest-environment jsdom */
import { beforeEach, describe, expect, it } from "vitest";
import {
  DEFAULT_FILE_TREE_WIDTH,
  FILE_TREE_WIDTH_STORAGE_KEY,
  MAX_FILE_TREE_WIDTH,
  MIN_FILE_TREE_WIDTH,
  clampFileTreeWidth,
  loadFileTreeWidth,
  saveFileTreeWidth,
} from "./fileTreeWidth";

describe("fileTreeWidth", () => {
  beforeEach(() => {
    localStorage.clear();
  });

  it("clamps values into [MIN, MAX] and falls back to default for non-finite input", () => {
    expect(clampFileTreeWidth(Number.NaN)).toBe(DEFAULT_FILE_TREE_WIDTH);
    expect(clampFileTreeWidth(Number.POSITIVE_INFINITY)).toBe(DEFAULT_FILE_TREE_WIDTH);
    expect(clampFileTreeWidth(MIN_FILE_TREE_WIDTH - 40)).toBe(MIN_FILE_TREE_WIDTH);
    expect(clampFileTreeWidth(MAX_FILE_TREE_WIDTH + 80)).toBe(MAX_FILE_TREE_WIDTH);
    expect(clampFileTreeWidth(250)).toBe(250);
  });

  it("returns default when storage is empty or corrupt", () => {
    expect(loadFileTreeWidth()).toBe(DEFAULT_FILE_TREE_WIDTH);
    localStorage.setItem(FILE_TREE_WIDTH_STORAGE_KEY, "not-a-number");
    expect(loadFileTreeWidth()).toBe(DEFAULT_FILE_TREE_WIDTH);
  });

  it("persists and loads clamped width", () => {
    saveFileTreeWidth(280);
    expect(loadFileTreeWidth()).toBe(280);
    saveFileTreeWidth(999);
    expect(loadFileTreeWidth()).toBe(MAX_FILE_TREE_WIDTH);
  });
});
