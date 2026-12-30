import { describe, expect, it } from "vitest";
import {
  isValidMoveTarget,
  parentDir,
  pruneEntriesCache,
  pruneExpandedDirs,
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

describe("pruneExpandedDirs", () => {
  it("returns an equal copy when a file is deleted", () => {
    const expanded = new Set(["src", "src/sub", "other"]);
    const next = pruneExpandedDirs(expanded, "src/a.ts", false);
    expect(next).not.toBe(expanded);
    expect([...next].sort()).toEqual(["other", "src", "src/sub"]);
  });

  it("drops the deleted directory and its nested descendants but keeps siblings", () => {
    const expanded = new Set(["src", "src/sub", "src/sub/deep", "src2", "other"]);
    const next = pruneExpandedDirs(expanded, "src", true);
    expect([...next].sort()).toEqual(["other", "src2"]);
  });

  it("does not drop a sibling whose path merely shares a string prefix", () => {
    const expanded = new Set(["src", "src2", "src2/nested"]);
    const next = pruneExpandedDirs(expanded, "src", true);
    expect([...next].sort()).toEqual(["src2", "src2/nested"]);
  });
});

describe("pruneEntriesCache", () => {
  const entry = (path: string, isDir = false): ThreadFsEntry => ({
    name: path.split("/").pop() ?? path,
    path,
    isDir,
    size: isDir ? null : 1,
    modifiedMs: isDir ? null : 1,
  });

  it("removes the deleted file from its parent listing and leaves the rest untouched", () => {
    const cache: Record<string, ThreadFsEntry[]> = {
      "": [entry("a.txt"), entry("src", true)],
      src: [entry("src/a.ts"), entry("src/b.ts")],
    };
    const next = pruneEntriesCache(cache, "a.txt", false);
    expect(next[""]?.map((item) => item.path)).toEqual(["src"]);
    expect(next.src).toBe(cache.src);

    const nested = pruneEntriesCache(cache, "src/a.ts", false);
    expect(nested.src?.map((item) => item.path)).toEqual(["src/b.ts"]);
    expect(nested[""]).toBe(cache[""]);
  });

  it("removes the deleted directory from its parent and drops its whole subtree cache", () => {
    const cache: Record<string, ThreadFsEntry[]> = {
      "": [entry("src", true), entry("docs", true)],
      src: [entry("src/sub", true)],
      "src/sub": [entry("src/sub/a.ts")],
      "src2": [entry("src2/c.ts")],
      docs: [entry("docs/readme.md")],
    };
    const next = pruneEntriesCache(cache, "src", true);
    expect(Object.keys(next).sort()).toEqual(["", "docs", "src2"]);
    expect(next[""]?.map((item) => item.path)).toEqual(["docs"]);
    expect(next.docs).toBe(cache.docs);
    expect(next.src2).toBe(cache.src2);
  });
});
