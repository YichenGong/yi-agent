import { describe, expect, it } from "vitest";
import { shortenPath } from "./shortenPath";

describe("shortenPath", () => {
  it("normalizes macOS and Linux home directories to ~", () => {
    expect(shortenPath("/Users/alice")).toBe("~");
    expect(shortenPath("/home/alice")).toBe("~");
    expect(shortenPath("/Users/alice/proj")).toBe("~/proj");
  });

  it("abbreviates long home paths keeping first and last segments", () => {
    expect(
      shortenPath("/Users/gongyichen/Documents/TechnicalStuff/projects/personalProjects/scratch-proj"),
    ).toBe("~/Documents/…/scratch-proj");
  });

  it("abbreviates long non-home absolute paths keeping first and last segments", () => {
    expect(shortenPath("/var/lib/docker/volumes/production/app-data")).toBe("/var/…/app-data");
  });

  it("keeps short absolute and relative paths untouched", () => {
    expect(shortenPath("/w")).toBe("/w");
    expect(shortenPath("src/App.tsx")).toBe("src/App.tsx");
    expect(shortenPath("~/Documents/app")).toBe("~/Documents/app");
  });

  it("normalizes Windows home paths, keeping short ones intact", () => {
    // Short Windows home path: normalizes to `~` but stays untouched (<= maxLength).
    expect(shortenPath("C:\\Users\\alice\\proj")).toBe("~/proj");
    // Long enough to exceed maxLength: first and last segments kept.
    expect(
      shortenPath("C:\\Users\\alice\\Documents\\TechnicalStuff\\projects\\personalProjects\\scratch-proj"),
    ).toBe("~/Documents/…/scratch-proj");
  });
});
