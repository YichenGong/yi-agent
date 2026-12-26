import { describe, it, expect } from "vitest";
import { threadStartParams, usesLocalPaths } from "./threadStart";
import { LOCAL_SLOT } from "./slots";

describe("threadStartParams", () => {
  it("omits cwd when not provided", () => {
    expect(threadStartParams()).toEqual({});
  });

  it("includes cwd when provided", () => {
    expect(threadStartParams("/tmp/x")).toEqual({ cwd: "/tmp/x" });
  });

  /**
   * 服务器模型：远端槽位的 `cwd` 是用户在那台机器上挑的真实远端目录，
   * 与本地同样要发出去——否则新建会话会落进 ssh 会话的 `$HOME`。
   */
  it("sends the chosen remote directory as cwd (remote slots take cwd too)", () => {
    expect(threadStartParams("/home/me/proj")).toEqual({ cwd: "/home/me/proj" });
  });

  it("sends draft config fields when provided", () => {
    expect(
      threadStartParams({
        cwd: "/p",
        permissionMode: "yolo",
        modelRef: "sonnet",
        reasoningEffort: "high",
      }),
    ).toEqual({
      cwd: "/p",
      permissionMode: "yolo",
      modelRef: "sonnet",
      reasoningEffort: "high",
    });
  });

  it("omits null and undefined draft config fields", () => {
    expect(
      threadStartParams({
        cwd: "/p",
        modelRef: null,
        reasoningEffort: null,
      }),
    ).toEqual({ cwd: "/p" });
    expect(threadStartParams({})).toEqual({});
  });
});

describe("usesLocalPaths", () => {
  it("is true only for the local slot", () => {
    expect(usesLocalPaths(LOCAL_SLOT)).toBe(true);
    expect(usesLocalPaths("srv-1")).toBe(false);
    // 空槽位不是本地：fail-closed 到「不要碰本机路径」。
    expect(usesLocalPaths("")).toBe(false);
  });
});
