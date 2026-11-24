import { describe, expect, it } from "vitest";
import { islandModelsEqual } from "./report";
import type { IslandModel } from "./model";

const empty: IslandModel = { running: [], finished: [], finishedOverflow: 0 };

const withOneRunning: IslandModel = {
  running: [{ threadId: "a", title: "A" }],
  finished: [],
  finishedOverflow: 0,
};

const withOneFinished: IslandModel = {
  running: [],
  finished: [{ threadId: "a", title: "A", outcome: "completed", completedAt: 100 }],
  finishedOverflow: 0,
};

describe("islandModelsEqual", () => {
  it("treats null as different from anything", () => {
    expect(islandModelsEqual(null, empty)).toBe(false);
  });

  it("compares structurally, not by identity", () => {
    expect(islandModelsEqual({ ...empty }, { ...empty })).toBe(true);
    expect(islandModelsEqual({ ...withOneRunning }, withOneRunning)).toBe(true);
  });

  it("detects a changed running title", () => {
    const renamed: IslandModel = {
      ...withOneRunning,
      running: [{ threadId: "a", title: "A renamed" }],
    };
    expect(islandModelsEqual(withOneRunning, renamed)).toBe(false);
  });

  it("detects a changed running id", () => {
    const other: IslandModel = {
      ...withOneRunning,
      running: [{ threadId: "b", title: "A" }],
    };
    expect(islandModelsEqual(withOneRunning, other)).toBe(false);
  });

  it("detects a changed outcome", () => {
    const failed: IslandModel = {
      ...withOneFinished,
      finished: [{ ...withOneFinished.finished[0], outcome: "failed" }],
    };
    expect(islandModelsEqual(withOneFinished, failed)).toBe(false);
  });

  it("detects a changed completedAt", () => {
    const later: IslandModel = {
      ...withOneFinished,
      finished: [{ ...withOneFinished.finished[0], completedAt: 200 }],
    };
    expect(islandModelsEqual(withOneFinished, later)).toBe(false);
  });

  it("detects a different overflow count", () => {
    expect(islandModelsEqual({ ...empty, finishedOverflow: 2 }, empty)).toBe(false);
  });

  it("detects a different length", () => {
    expect(islandModelsEqual(withOneRunning, empty)).toBe(false);
  });
});
