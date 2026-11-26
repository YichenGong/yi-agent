import { describe, expect, it } from "vitest";
import { islandModelsEqual } from "./report";
import type { IslandModel } from "./model";

const empty: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

const withOneRunning: IslandModel = {
  awaiting: [],
  running: [{ threadId: "a", title: "A" }],
  finished: [],
  finishedOverflow: 0,
};

const withOneFinished: IslandModel = {
  awaiting: [],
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

  // 以下三条补的是「已有一条完成项之后的变化」。缺了它们时，把 finished 的
  // 长度判据或 title / threadId 比较删掉，上面 8 条仍会全过 —— 而「任务刚
  // 跑完、完成项第一次出现」正是本功能存在的理由，漏报等于灵动岛不响。
  it("detects a finished item appearing from an empty list", () => {
    expect(islandModelsEqual(empty, withOneFinished)).toBe(false);
  });

  it("detects a changed finished title", () => {
    const renamed: IslandModel = {
      ...withOneFinished,
      finished: [{ ...withOneFinished.finished[0], title: "A renamed" }],
    };
    expect(islandModelsEqual(withOneFinished, renamed)).toBe(false);
  });

  it("detects a changed finished id", () => {
    const other: IslandModel = {
      ...withOneFinished,
      finished: [{ ...withOneFinished.finished[0], threadId: "b" }],
    };
    expect(islandModelsEqual(withOneFinished, other)).toBe(false);
  });
});
