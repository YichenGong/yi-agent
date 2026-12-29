import { describe, expect, it } from "vitest";
import {
  isValidMoveTarget,
  parentDir,
  remapEntriesCache,
  remapExpandedDirs,
  resolveDropTargetDir,
} from "./fileTreeDnd";
import type { ThreadFsEntry } from "./generated/ThreadFsEntry";

describe("fileTreeDnd", () => {
  it("computes parentDir for root and nested paths", () => {
    expect(parentDir("")).toBe("");
    expect(parentDir("README.md")).toBe("");
    expect(parentDir("src/a.ts")).toBe("src");
    expect(parentDir("a/b/c.ts")).toBe("a/b");
  });

  it("resolves drop target dir like VS Code", () => {
    expect(resolveDropTargetDir(null, false)).toBe("");
    expect(resolveDropTargetDir("src", true)).toBe("src");
    expect(resolveDropTargetDir("src/app.ts", false)).toBe("src");
    expect(resolveDropTargetDir("README.md", false)).toBe("");
  });

  it("filters invalid move targets (same parent, self, descendant)", () => {
    expect(isValidMoveTarget("src/a.ts", false, "src")).toBe(false);
    expect(isValidMoveTarget("src/a.ts", false, "")).toBe(true);
    expect(isValidMoveTarget("src/a.ts", false, "lib")).toBe(true);
    expect(isValidMoveTarget("src", true, "")).toBe(false);
    expect(isValidMoveTarget("src", true, "src")).toBe(false);
    expect(isValidMoveTarget("src", true, "src/nested")).toBe(false);
    expect(isValidMoveTarget("src", true, "src2")).toBe(true);
  });

  it("remaps expandedDirs and entriesByDir when moving a directory", () => {
    const expanded = new Set(["src", "src/sub", "src2", "other"]);
    const nextExpanded = remapExpandedDirs(expanded, "src", "pkg/src");
    expect([...nextExpanded].sort()).toEqual(["other", "pkg/src", "pkg/src/sub", "src2"]);

    const entry = (path: string, isDir = false): ThreadFsEntry => ({
      name: path.split("/").pop() ?? path,
      path,
      isDir,
      size: isDir ? null : 1,
      modifiedMs: isDir ? null : 1,
    });
    const cache: Record<string, ThreadFsEntry[]> = {
      src: [entry("src/sub", true)],
      "src/sub": [entry("src/sub/a.ts")],
      other: [entry("other/b.ts")],
    };
    const nextCache = remapEntriesCache(cache, "src", "pkg/src");
    expect(Object.keys(nextCache).sort()).toEqual(["other", "pkg/src", "pkg/src/sub"]);
    expect(nextCache["pkg/src/sub"]?.[0]?.path).toBe("pkg/src/sub/a.ts");
  });
});
