import { describe, expect, it } from "vitest";
import {
  CHECK_INTERVAL_MS,
  INITIAL_CHECK_DELAY_MS,
  computeDownloadPercent,
  reduceUpdaterState,
  summarizeReleaseNotes,
  type UpdaterState,
} from "./appUpdater";

describe("appUpdater", () => {
  it("exports expected timing constants", () => {
    expect(INITIAL_CHECK_DELAY_MS).toBe(5_000);
    expect(CHECK_INTERVAL_MS).toBe(4 * 60 * 60 * 1000);
  });

  it("computes clamped integer download percent or null when total unknown", () => {
    expect(computeDownloadPercent(0, null)).toBeNull();
    expect(computeDownloadPercent(50, 0)).toBeNull();
    expect(computeDownloadPercent(50, -10)).toBeNull();
    expect(computeDownloadPercent(0, 100)).toBe(0);
    expect(computeDownloadPercent(33, 100)).toBe(33);
    expect(computeDownloadPercent(150, 100)).toBe(100);
  });

  it("transitions idle -> checking -> available -> downloading -> installing", () => {
    let s: UpdaterState = { phase: "idle" };
    s = reduceUpdaterState(s, { type: "check_start" });
    expect(s).toEqual({ phase: "checking" });

    s = reduceUpdaterState(s, { type: "check_available", version: "0.1.26", notes: "Fix bug" });
    expect(s).toEqual({ phase: "available", version: "0.1.26", notes: "Fix bug" });

    s = reduceUpdaterState(s, { type: "download_start", version: "0.1.26", totalBytes: 200 });
    expect(s).toEqual({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 0,
      totalBytes: 200,
      percent: 0,
    });

    s = reduceUpdaterState(s, { type: "download_progress", chunkBytes: 50 });
    expect(s).toEqual({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 50,
      totalBytes: 200,
      percent: 25,
    });

    s = reduceUpdaterState(s, { type: "install_start" });
    expect(s).toEqual({ phase: "installing", version: "0.1.26" });
  });

  it("ignores background check actions while downloading or installing", () => {
    const downloading: UpdaterState = {
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 40,
      totalBytes: 100,
      percent: 40,
    };
    expect(reduceUpdaterState(downloading, { type: "check_start" })).toEqual(downloading);
    expect(reduceUpdaterState(downloading, { type: "check_none" })).toEqual(downloading);
    expect(
      reduceUpdaterState(downloading, {
        type: "check_available",
        version: "0.1.27",
        notes: null,
      }),
    ).toEqual(downloading);

    const installing: UpdaterState = { phase: "installing", version: "0.1.26" };
    expect(reduceUpdaterState(installing, { type: "check_none" })).toEqual(installing);
  });

  it("keeps available state when a background check_start runs so button does not flicker", () => {
    const avail: UpdaterState = { phase: "available", version: "0.1.26", notes: null };
    expect(reduceUpdaterState(avail, { type: "check_start" })).toEqual(avail);
  });

  it("records error state with version and allows retrying download_start", () => {
    const downloading: UpdaterState = {
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 10,
      totalBytes: 100,
      percent: 10,
    };
    const errored = reduceUpdaterState(downloading, {
      type: "fail",
      version: "0.1.26",
      message: "network timeout",
    });
    expect(errored).toEqual({
      phase: "error",
      version: "0.1.26",
      message: "network timeout",
    });

    const retried = reduceUpdaterState(errored, {
      type: "download_start",
      version: "0.1.26",
      totalBytes: null,
    });
    expect(retried).toEqual({
      phase: "downloading",
      version: "0.1.26",
      downloadedBytes: 0,
      totalBytes: null,
      percent: null,
    });
  });

  it("summarizes multiline release notes cleanly", () => {
    expect(summarizeReleaseNotes(null)).toBeNull();
    expect(summarizeReleaseNotes("   \n  ")).toBeNull();
    expect(summarizeReleaseNotes("Line 1\n\nLine 2")).toBe("Line 1 Line 2");
    expect(summarizeReleaseNotes("a".repeat(200), 20)).toBe(`${"a".repeat(19)}…`);
  });
});
