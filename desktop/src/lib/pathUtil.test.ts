import { describe, expect, it } from "vitest";
import { pathBasename } from "./pathUtil";

describe("pathBasename", () => {
  it("handles POSIX paths", () => {
    expect(pathBasename("/Users/me/repo")).toBe("repo");
    expect(pathBasename("/Users/me/repo/")).toBe("repo");
  });
  it("handles Windows drive and UNC paths", () => {
    expect(pathBasename("C:\\Users\\me\\repo")).toBe("repo");
    expect(pathBasename("C:\\Users\\me\\repo\\")).toBe("repo");
    expect(pathBasename("\\\\server\\share\\repo")).toBe("repo");
  });
  it("handles empty, root, and bare-name edge cases", () => {
    expect(pathBasename("")).toBe("");
    expect(pathBasename("/")).toBe("");
    expect(pathBasename("C:\\")).toBe("C:");
    expect(pathBasename("repo")).toBe("repo");
    expect(pathBasename("/Users/me/repo///")).toBe("repo");
  });
});
