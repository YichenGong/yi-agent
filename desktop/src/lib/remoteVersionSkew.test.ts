import { describe, expect, it } from "vitest";
import {
  isRemoteVersionOutdated,
  parseSemverTriplet,
  parseServerVersion,
} from "./remoteVersionSkew";

describe("remoteVersionSkew", () => {
  it("extracts serverInfo.version from initialize response", () => {
    expect(parseServerVersion({ serverInfo: { version: "0.1.30" } })).toBe("0.1.30");
    expect(parseServerVersion({ serverInfo: { version: " 0.1.31-dev " } })).toBe("0.1.31-dev");
    expect(parseServerVersion({ serverInfo: {} })).toBeNull();
    expect(parseServerVersion({})).toBeNull();
  });

  it("parses semver triplets with optional leading v or prerelease suffix", () => {
    expect(parseSemverTriplet("0.1.31")).toEqual([0, 1, 31]);
    expect(parseSemverTriplet("v1.2.3-rc.1")).toEqual([1, 2, 3]);
    expect(parseSemverTriplet("invalid")).toBeNull();
  });

  it("detects outdated remote version without false positives", () => {
    expect(isRemoteVersionOutdated("0.1.30", "0.1.31")).toBe(true);
    expect(isRemoteVersionOutdated("0.1.31", "0.1.31")).toBe(false);
    expect(isRemoteVersionOutdated("0.2.0", "0.1.31")).toBe(false);
    expect(isRemoteVersionOutdated("0.1.31-dev", "0.1.31")).toBe(false);
    expect(isRemoteVersionOutdated(null, "0.1.31")).toBe(false);
    expect(isRemoteVersionOutdated("unknown", "0.1.31")).toBe(false);
  });
});
