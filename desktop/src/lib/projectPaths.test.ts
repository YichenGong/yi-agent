import { describe, expect, it } from "vitest";
import { projectPaths } from "./projectPaths";

describe("projectPaths", () => {
  it("lists extra projects first, then recent dirs, deduped and ordered", () => {
    expect(
      projectPaths(
        [{ path: "/w/a" }, { path: "/w/b" }, { path: "/w/a" }, { path: "  " }],
        ["/w/c", "/w/a"],
      ),
    ).toEqual(["/w/c", "/w/a", "/w/b"]);
    expect(projectPaths([], [])).toEqual([]);
    // 缺省不额外点名任何项目：只用最近目录。
    expect(projectPaths([{ path: "/w/a" }])).toEqual(["/w/a"]);
  });
});
