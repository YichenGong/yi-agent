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

const withOneAwaiting = (patch: Partial<{ threadId: string; title: string; awaitingSince: number }> = {}): IslandModel => ({
  awaiting: [
    {
      slot: "local",
      threadId: patch.threadId ?? "p1",
      title: patch.title ?? "重构登录",
      awaitingSince: patch.awaitingSince ?? 1000,
    },
  ],
  running: [],
  finished: [],
  finishedOverflow: 0,
});

/**
 * 逐字段的「变了就必须报」矩阵。按 running / finished / awaiting 分组：
 * 缺了任一组时，删掉对应字段的比较仍会全绿，而「任务刚跑完 / 刚开始等审批」
 * 正是本功能存在的理由（漏报等于灵动岛不响）。
 */
const CHANGED_FIELDS: Array<{ group: string; label: string; a: IslandModel; b: IslandModel }> = [
  // running
  {
    group: "running",
    label: "running title",
    a: withOneRunning,
    b: { ...withOneRunning, running: [{ slot: "local", threadId: "a", title: "A renamed" }] },
  },
  {
    group: "running",
    label: "running id",
    a: withOneRunning,
    b: { ...withOneRunning, running: [{ slot: "local", threadId: "b", title: "A" }] },
  },
  {
    group: "running",
    label: "running length",
    a: withOneRunning,
    b: empty,
  },
  // finished
  {
    group: "finished",
    label: "finished outcome",
    a: withOneFinished,
    b: { ...withOneFinished, finished: [{ ...withOneFinished.finished[0], outcome: "failed" }] },
  },
  {
    group: "finished",
    label: "finished completedAt",
    a: withOneFinished,
    b: { ...withOneFinished, finished: [{ ...withOneFinished.finished[0], completedAt: 200 }] },
  },
  {
    group: "finished",
    label: "finished appearing from an empty list",
    a: empty,
    b: withOneFinished,
  },
  {
    group: "finished",
    label: "finished title",
    a: withOneFinished,
    b: { ...withOneFinished, finished: [{ ...withOneFinished.finished[0], title: "A renamed" }] },
  },
  {
    group: "finished",
    label: "finished id",
    a: withOneFinished,
    b: { ...withOneFinished, finished: [{ ...withOneFinished.finished[0], threadId: "b" }] },
  },
  {
    group: "finished",
    label: "finishedOverflow",
    a: { ...empty, finishedOverflow: 2 },
    b: empty,
  },
  // awaiting
  {
    group: "awaiting",
    label: "awaiting item appearing",
    a: empty,
    b: withOneAwaiting(),
  },
  {
    group: "awaiting",
    label: "awaiting timestamp",
    a: withOneAwaiting({ awaitingSince: 1000 }),
    b: withOneAwaiting({ awaitingSince: 2000 }),
  },
  {
    group: "awaiting",
    label: "awaiting thread id",
    a: withOneAwaiting({ threadId: "p1" }),
    b: withOneAwaiting({ threadId: "p2" }),
  },
  {
    group: "awaiting",
    label: "awaiting title",
    a: withOneAwaiting({ title: "重构登录" }),
    b: withOneAwaiting({ title: "重构登录（改名）" }),
  },
];

describe("islandModelsEqual", () => {
  it("treats null as different from anything", () => {
    expect(islandModelsEqual(null, empty)).toBe(false);
  });

  it("compares structurally, not by identity", () => {
    expect(islandModelsEqual({ ...empty }, { ...empty })).toBe(true);
    expect(islandModelsEqual({ ...withOneRunning }, withOneRunning)).toBe(true);
  });

  it.each([
    { group: "running", rows: CHANGED_FIELDS.filter((r) => r.group === "running") },
    { group: "finished", rows: CHANGED_FIELDS.filter((r) => r.group === "finished") },
    { group: "awaiting", rows: CHANGED_FIELDS.filter((r) => r.group === "awaiting") },
  ])("detects a changed $group field", ({ rows }) => {
    for (const { label, a, b } of rows) {
      expect(islandModelsEqual(a, b), label).toBe(false);
    }
  });

  it("does not report a change when awaiting is identical", () => {
    expect(islandModelsEqual(withOneAwaiting(), withOneAwaiting())).toBe(true);
  });
});
