import { describe, expect, it } from "vitest";
import {
  countRunningSessions,
  runningAgentsLabel,
  runningIndicatorItems,
  runningIndicatorSummary,
  runningSessionsLabel,
} from "./runningSessions";
import type { ThreadStatus } from "./protocol";

/** 按 [id, status] 对构造入参,避免测试里手写一大堆 Map.set。 */
const map = (...entries: [string, ThreadStatus][]) => new Map(entries);

describe("countRunningSessions", () => {
  it("returns 0 for an empty map", () => {
    expect(countRunningSessions(new Map())).toBe(0);
  });

  it("returns 0 when every thread is idle", () => {
    expect(countRunningSessions(map(["a", "idle"], ["b", "idle"]))).toBe(0);
  });

  // 本设计的核心语义:停在审批窗口的会话**不算**在跑(它在等人,没在干活)。
  it("does not count awaiting_approval", () => {
    expect(countRunningSessions(map(["a", "awaiting_approval"], ["b", "awaiting_approval"]))).toBe(0);
  });

  it("counts only running when statuses are mixed", () => {
    const s = map(
      ["a", "idle"],
      ["b", "running"],
      ["c", "awaiting_approval"],
      ["d", "running"],
      ["e", "idle"],
    );
    expect(countRunningSessions(s)).toBe(2);
  });

  it("counts every entry when all are running", () => {
    expect(countRunningSessions(map(["a", "running"], ["b", "running"], ["c", "running"]))).toBe(3);
  });
});

describe("runningSessionsLabel", () => {
  it("renders the exact copy", () => {
    expect(runningSessionsLabel(3)).toBe("3 个会话运行中");
    expect(runningSessionsLabel(1)).toBe("1 个会话运行中");
  });
});

describe("runningAgentsLabel", () => {
  it("renders the exact copy", () => {
    expect(runningAgentsLabel(5)).toBe("5 个智能体运行中");
    expect(runningAgentsLabel(1)).toBe("1 个智能体运行中");
  });
});

describe("runningIndicatorItems", () => {
  it("returns empty array when neither sessions nor subagents are running", () => {
    expect(runningIndicatorItems(0, 0)).toEqual([]);
  });

  it("returns only the session label when no subagents are running", () => {
    expect(runningIndicatorItems(2, 0)).toEqual(["2 个会话运行中"]);
  });

  it("returns only the agents label when only subagents are running", () => {
    expect(runningIndicatorItems(0, 3)).toEqual(["3 个智能体运行中"]);
  });

  it("returns both session and total-agent labels when both are running", () => {
    expect(runningIndicatorItems(2, 3)).toEqual(["2 个会话运行中", "5 个智能体运行中"]);
  });
});

describe("runningIndicatorSummary", () => {
  it("returns empty string when nothing is running", () => {
    expect(runningIndicatorSummary(0, 0)).toBe("");
  });

  it("matches the single label when only one kind is running", () => {
    expect(runningIndicatorSummary(2, 0)).toBe("2 个会话运行中");
    expect(runningIndicatorSummary(0, 3)).toBe("3 个智能体运行中");
  });

  it("combines both figures when both are running", () => {
    expect(runningIndicatorSummary(2, 3)).toBe("2 个会话运行中，共 5 个智能体运行中");
  });
});
