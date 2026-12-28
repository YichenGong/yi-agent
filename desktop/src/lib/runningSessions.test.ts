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
  it("counts only running sessions across status mixes", () => {
    const cases: Array<{ label: string; input: Map<string, ThreadStatus>; expected: number }> = [
      { label: "empty map", input: new Map<string, ThreadStatus>(), expected: 0 },
      {
        label: "every thread is idle",
        input: map(["a", "idle"], ["b", "idle"]),
        expected: 0,
      },
      // 本设计的核心语义:停在审批窗口的会话**不算**在跑(它在等人,没在干活)。
      {
        label: "awaiting_approval is not counted",
        input: map(["a", "awaiting_approval"], ["b", "awaiting_approval"]),
        expected: 0,
      },
      {
        label: "mixed statuses count only running",
        input: map(
          ["a", "idle"],
          ["b", "running"],
          ["c", "awaiting_approval"],
          ["d", "running"],
          ["e", "idle"],
        ),
        expected: 2,
      },
      {
        label: "all running",
        input: map(["a", "running"], ["b", "running"], ["c", "running"]),
        expected: 3,
      },
    ];
    for (const { label, input, expected } of cases) {
      expect(countRunningSessions(input), label).toBe(expected);
    }
  });
});

describe("running labels", () => {
  it("renders the exact copy", () => {
    const cases: Array<{ label: string; actual: () => string; expected: string }> = [
      { label: "runningSessionsLabel(3)", actual: () => runningSessionsLabel(3), expected: "3 个会话运行中" },
      { label: "runningSessionsLabel(1)", actual: () => runningSessionsLabel(1), expected: "1 个会话运行中" },
      { label: "runningAgentsLabel(5)", actual: () => runningAgentsLabel(5), expected: "5 个智能体运行中" },
      { label: "runningAgentsLabel(1)", actual: () => runningAgentsLabel(1), expected: "1 个智能体运行中" },
    ];
    for (const { label, actual, expected } of cases) {
      expect(actual(), label).toBe(expected);
    }
  });
});

describe("runningIndicatorItems & runningIndicatorSummary", () => {
  it("composes items and summary for session/subagent counts", () => {
    const cases: Array<{ sessions: number; agents: number; items: string[]; summary: string }> = [
      { sessions: 0, agents: 0, items: [], summary: "" },
      { sessions: 2, agents: 0, items: ["2 个会话运行中"], summary: "2 个会话运行中" },
      { sessions: 0, agents: 3, items: ["3 个智能体运行中"], summary: "3 个智能体运行中" },
      {
        sessions: 2,
        agents: 3,
        items: ["2 个会话运行中", "5 个智能体运行中"],
        summary: "2 个会话运行中，共 5 个智能体运行中",
      },
    ];
    for (const { sessions, agents, items, summary } of cases) {
      const label = `${sessions} sessions / ${agents} subagents`;
      expect(runningIndicatorItems(sessions, agents), label).toEqual(items);
      expect(runningIndicatorSummary(sessions, agents), label).toBe(summary);
    }
  });
});
