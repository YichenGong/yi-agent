import { describe, expect, it } from "vitest";
import { islandModelsEqual } from "./report";
import type { IslandModel } from "./model";

const empty: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };

const withOneRunning: IslandModel = {
  awaiting: [],
  running: [{ slot: "local", threadId: "a", title: "A" }],
  finished: [],
  finishedOverflow: 0,
};

const withOneFinished: IslandModel = {
  awaiting: [],
  running: [],
  finished: [{ slot: "local", threadId: "a", title: "A", outcome: "completed", completedAt: 100 }],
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
      running: [{ slot: "local", threadId: "a", title: "A renamed" }],
    };
    expect(islandModelsEqual(withOneRunning, renamed)).toBe(false);
  });

  it("detects a changed running id", () => {
    const other: IslandModel = {
      ...withOneRunning,
      running: [{ slot: "local", threadId: "b", title: "A" }],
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

  // 以下五条补的是「等审批」。与上面完成项同理：只留「出现 / 时间变了」两条时，
  // 把 threadId 或 title 的比较删掉仍会全过 —— 而「另一条会话开始等审批了」
  // 同样必须上报，否则岛还停在旧内容上。
  it("detects an awaiting item appearing", () => {
    const a: IslandModel = { awaiting: [], running: [], finished: [], finishedOverflow: 0 };
    const b: IslandModel = {
      awaiting: [{ slot: "local", threadId: "p1", title: "重构登录", awaitingSince: 1000 }],
      running: [],
      finished: [],
      finishedOverflow: 0,
    };
    expect(islandModelsEqual(a, b)).toBe(false);
  });

  it("detects a changed awaiting timestamp", () => {
    const mk = (since: number): IslandModel => ({
      awaiting: [{ slot: "local", threadId: "p1", title: "重构登录", awaitingSince: since }],
      running: [],
      finished: [],
      finishedOverflow: 0,
    });
    expect(islandModelsEqual(mk(1000), mk(2000))).toBe(false);
  });

  it("detects a changed awaiting thread id", () => {
    const mk = (threadId: string): IslandModel => ({
      awaiting: [{ slot: "local", threadId, title: "重构登录", awaitingSince: 1000 }],
      running: [],
      finished: [],
      finishedOverflow: 0,
    });
    expect(islandModelsEqual(mk("p1"), mk("p2"))).toBe(false);
  });

  it("detects a changed awaiting title", () => {
    const mk = (title: string): IslandModel => ({
      awaiting: [{ slot: "local", threadId: "p1", title, awaitingSince: 1000 }],
      running: [],
      finished: [],
      finishedOverflow: 0,
    });
    expect(islandModelsEqual(mk("重构登录"), mk("重构登录（改名）"))).toBe(false);
  });

  it("does not report a change when awaiting is identical", () => {
    const mk = (): IslandModel => ({
      awaiting: [{ slot: "local", threadId: "p1", title: "重构登录", awaitingSince: 1000 }],
      running: [],
      finished: [],
      finishedOverflow: 0,
    });
    expect(islandModelsEqual(mk(), mk())).toBe(true);
  });
});
