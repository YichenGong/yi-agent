import { describe, expect, it } from "vitest";
import { formatAppVersion, resolveAppVersion } from "./appVersion";

describe("formatAppVersion", () => {
  it("returns null for empty or missing input", () => {
    expect(formatAppVersion(undefined)).toBeNull();
    expect(formatAppVersion(null)).toBeNull();
    expect(formatAppVersion("")).toBeNull();
    expect(formatAppVersion("   ")).toBeNull();
    expect(formatAppVersion("v")).toBeNull();
    expect(formatAppVersion("V  ")).toBeNull();
  });

  it("prefixes bare versions with lowercase v", () => {
    expect(formatAppVersion("0.1.26")).toBe("v0.1.26");
    expect(formatAppVersion("  0.1.26-rc.1  ")).toBe("v0.1.26-rc.1");
  });

  it("avoids doubling an existing v/V prefix", () => {
    expect(formatAppVersion("v0.1.26")).toBe("v0.1.26");
    expect(formatAppVersion("V0.1.26")).toBe("v0.1.26");
  });
});

describe("resolveAppVersion", () => {
  it("prefers the Tauri shell version over the server version", () => {
    expect(resolveAppVersion("0.1.26", "0.1.25")).toBe("v0.1.26");
  });

  it("falls back to the server version when shell version is missing or blank", () => {
    expect(resolveAppVersion(null, "0.1.26")).toBe("v0.1.26");
    expect(resolveAppVersion("   ", "v0.1.26")).toBe("v0.1.26");
  });

  it("returns null when neither source has a valid version", () => {
    expect(resolveAppVersion(null, null)).toBeNull();
    expect(resolveAppVersion("", undefined)).toBeNull();
  });
});
