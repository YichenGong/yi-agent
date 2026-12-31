import { describe, expect, it } from "vitest";

import {
  formatBytes,
  formatSpeed,
  progressPercent,
  type RemoteInstallProgress,
} from "./formatTransfer";

describe("formatBytes", () => {
  it("uses 1024-based units with integer KB and one-decimal MB/GB", () => {
    expect(formatBytes(0)).toBe("0 B");
    expect(formatBytes(512 * 1024)).toBe("512 KB");
    expect(formatBytes(Math.round(6.4 * 1024 * 1024))).toBe("6.4 MB");
    expect(formatBytes(Math.round(1.5 * 1024 * 1024 * 1024))).toBe("1.5 GB");
  });

  it("trims a trailing .0 on MB/GB and stays safe for negative/non-finite input", () => {
    expect(formatBytes(2 * 1024 * 1024)).toBe("2 MB");
    expect(formatBytes(-5)).toBe("0 B");
    expect(formatBytes(Number.NaN)).toBe("0 B");
    expect(formatBytes(900)).toBe("900 B");
  });
});

describe("formatSpeed", () => {
  it("formats 1024-based per-second rates", () => {
    expect(formatSpeed(327680)).toBe("320 KB/s");
    expect(formatSpeed(Math.round(1.5 * 1024 * 1024))).toBe("1.5 MB/s");
    expect(formatSpeed(512)).toBe("512 B/s");
    expect(formatSpeed(-1)).toBe("0 B/s");
  });
});

describe("progressPercent", () => {
  it("returns null when progress or totalBytes is missing or non-positive", () => {
    expect(progressPercent(null)).toBeNull();
    expect(progressPercent(undefined)).toBeNull();
    expect(progressPercent({ transferredBytes: 100 })).toBeNull();
    expect(progressPercent({ transferredBytes: 100, totalBytes: 0 })).toBeNull();
    expect(progressPercent({ transferredBytes: 100, totalBytes: -1 })).toBeNull();
  });

  it("rounds to an integer percent", () => {
    const progress: RemoteInstallProgress = {
      transferredBytes: 6_400_000,
      totalBytes: 15_200_000,
    };
    expect(progressPercent(progress)).toBe(42);
  });

  it("clamps below 0 and above 100", () => {
    expect(
      progressPercent({ transferredBytes: -10, totalBytes: 100 }),
    ).toBe(0);
    expect(
      progressPercent({ transferredBytes: 200, totalBytes: 100 }),
    ).toBe(100);
  });
});
