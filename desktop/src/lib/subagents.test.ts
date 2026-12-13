import { describe, it, expect, vi } from "vitest";
import {
  activeSubagentCount,
  applyChildrenUpdated,
  childrenOf,
  formatSubagentRoleLabel,
  isFinished,
  openTarget,
  shortTaskId,
  SubagentRailStore,
  subagentState,
  TERMINAL_STATES,
  toRow,
  totalTokens,
} from "./subagents";

/** 测试用的子任务。`usage` 恒为零：本文件测的是折叠逻辑，不关心用量。 */
const ZERO_USAGE = { inputTokens: 0, outputTokens: 0, cacheReadTokens: 0 };

const child = (
  taskId: string,
  state: string,
  lastStep?: string,
): {
  taskId: string;
  state: string;
  objective?: string;
  lastStep?: string;
  usage: typeof ZERO_USAGE;
} => ({
  taskId,
  state,
  objective: `objective of ${taskId}`,
  lastStep,
  usage: ZERO_USAGE,
});

import { setActiveLocale } from "./i18n";
describe("activeSubagentCount", () => {
  it("counts exactly the rows the state table calls active", () => {
    const rows = applyChildrenUpdated([
      child("a", "running"),
      child("b", "waiting_for_permission"),
      child("c", "queued"),
      child("d", "completed"),
      child("e", "failed"),
    ]);
    // 与表同一判据：入口与 Tab 栏都调它，不各自过滤一遍。
    expect(activeSubagentCount(rows)).toBe(3);
    expect(activeSubagentCount(rows)).toBe(
      rows.filter((r) => subagentState(r.state).active).length,
    );
  });

  it("answers zero for an empty rail and for a fully settled one", () => {
    expect(activeSubagentCount([])).toBe(0);
    expect(activeSubagentCount(applyChildrenUpdated([child("a", "completed")]))).toBe(0);
  });
});

describe("subagents folding", () => {
  it("folds children/updated notifications into the rail list", () => {
    const rows = applyChildrenUpdated([child("a", "running", "step a"), child("b", "running")]);
    expect(rows.map((r) => r.taskId)).toEqual(["a", "b"]);
    expect(rows[0].objective).toBe("objective of a");
    expect(rows[0].lastStep).toBe("step a");
  });

  it("presents the full core state table with the same labels the TUI uses", () => {
    const expected: Array<[string, string, string, boolean, boolean]> = [
      ["queued", "排队中", "neutral", false, true],
      ["running", "运行中", "warning", false, true],
      ["waiting_for_resource", "等待资源", "warning", false, true],
      ["waiting_for_permission", "等待授权", "warning", false, true],
      ["waiting_for_children", "等待子任务", "warning", false, true],
      ["paused", "已暂停", "neutral", false, false],
      ["completed", "已完成", "success", true, false],
      ["completed_no_changes", "已完成，无变更", "success", true, false],
      ["blocked", "已阻塞", "danger", true, false],
      ["stalled", "已停滞", "danger", true, false],
      ["timed_out", "已超时", "danger", true, false],
      ["budget_exhausted", "预算耗尽", "danger", true, false],
      ["failed", "失败", "danger", true, false],
      ["cancelled", "已取消", "neutral", true, false],
      ["recovery_required", "需要恢复", "danger", true, false],
      // 存储层把这两个拼写直接写进 `tasks.state_json`，也就是子任务列表读的那一列；
      // 运行期把三者折回同一个 `TaskState::RecoveryRequired`，这里照同一判据呈现。
      ["recovery_gated", "需要恢复", "danger", true, false],
      ["recovery_attested", "需要恢复", "danger", true, false],
    ];
    for (const [state, label, tone, finished, active] of expected) {
      expect(subagentState(state)).toEqual({ label, tone, finished, active });
    }
    expect(expected).toHaveLength(17);
  });

  it("classifies paused, terminal waits and unknown without counting them active", () => {
    expect(isFinished("blocked")).toBe(true);
    expect(isFinished("recovery_required")).toBe(true);
    expect(subagentState("paused")).toMatchObject({ label: "已暂停", active: false, finished: false });
    expect(subagentState("waiting_for_permission")).toMatchObject({ label: "等待授权", active: true });
    expect(subagentState("future_state")).toMatchObject({ label: "future_state", active: false, finished: false });
    expect(subagentState("").label).toBe("状态未知");
    expect(subagentState("constructor")).toMatchObject({ label: "constructor", active: false, finished: false });
  });

  it("only counts the five live states as active", () => {
    const states = [
      "queued",
      "running",
      "waiting_for_resource",
      "waiting_for_permission",
      "waiting_for_children",
      "paused",
      "completed",
      "completed_no_changes",
      "blocked",
      "stalled",
      "timed_out",
      "budget_exhausted",
      "failed",
      "cancelled",
      "recovery_required",
      "recovery_gated",
      "recovery_attested",
      "future_state",
      "",
    ];
    const active = states.filter((state) => subagentState(state).active);
    expect(active).toEqual([
      "queued",
      "running",
      "waiting_for_resource",
      "waiting_for_permission",
      "waiting_for_children",
    ]);
  });

  it("derives TERMINAL_STATES from the same table so the two cannot drift", () => {
    expect([...TERMINAL_STATES].sort()).toEqual(
      [
        "completed",
        "completed_no_changes",
        "blocked",
        "stalled",
        "timed_out",
        "budget_exhausted",
        "failed",
        "cancelled",
        "recovery_required",
        "recovery_gated",
        "recovery_attested",
      ].sort(),
    );
    for (const state of TERMINAL_STATES) {
      expect(subagentState(state).finished).toBe(true);
    }
  });

  it("keeps a terminal child in the list but marks it finished", () => {
    const rows = applyChildrenUpdated([child("done", "completed", "should not show")]);
    expect(rows).toHaveLength(1);
    expect(rows[0].finished).toBe(true);
    expect(rows[0].lastStep).toBeNull();
  });

  it("treats every terminal state core reports as finished", () => {
    // 表里 17 条状态；终态 11 条，其余 6 条都不是终态。
    const terminal = [
      "completed",
      "completed_no_changes",
      "blocked",
      "stalled",
      "timed_out",
      "budget_exhausted",
      "failed",
      "cancelled",
      "recovery_required",
      "recovery_gated",
      "recovery_attested",
    ];
    const live = [
      "queued",
      "running",
      "waiting_for_resource",
      "waiting_for_permission",
      "waiting_for_children",
      "paused",
    ];
    for (const state of terminal) {
      expect(isFinished(state)).toBe(true);
    }
    for (const state of live) {
      expect(isFinished(state)).toBe(false);
    }
    // 未知状态不推定终态：不在表里就不是「已完成」。
    expect(isFinished("future_state")).toBe(false);
    expect(isFinished("constructor")).toBe(false);
  });

  it("keeps a step for no terminal state, including the two recovery spellings", () => {
    const terminal = [
      "completed",
      "completed_no_changes",
      "blocked",
      "stalled",
      "timed_out",
      "budget_exhausted",
      "failed",
      "cancelled",
      "recovery_required",
      "recovery_gated",
      "recovery_attested",
    ];
    for (const state of terminal) {
      expect(toRow(child(`t-${state}`, state, "still running tests")).lastStep).toBeNull();
    }
    expect(toRow(child("t-paused", "paused", "已提交的步骤")).lastStep).toBe("已提交的步骤");
  });

  it("keeps null objective and step null instead of inventing text", () => {
    const bare = toRow({
      taskId: "task-a31f",
      state: "running",
      objective: null,
      lastStep: null,
      usage: ZERO_USAGE,
    });
    expect(bare.objective).toBeNull();
    expect(bare.lastStep).toBeNull();

    const bareFinished = toRow({
      taskId: "task-b31f",
      state: "blocked",
      objective: null,
      lastStep: null,
      usage: ZERO_USAGE,
    });
    expect(bareFinished.objective).toBeNull();
    expect(bareFinished.lastStep).toBeNull();
  });

  it("replaces the whole list rather than merging, so a dropped child disappears", () => {
    const store = new SubagentRailStore();
    store.set("thread-1", [child("a", "running"), child("b", "running")]);
    store.applyNotification("thread-1", [child("a", "running")]);
    expect(store.get("thread-1").map((r) => r.taskId)).toEqual(["a"]);
  });

  it("keeps conversations separate", () => {
    const store = new SubagentRailStore();
    store.set("thread-1", [child("a", "running")]);
    store.set("thread-2", [child("b", "running")]);
    expect(store.get("thread-1").map((r) => r.taskId)).toEqual(["a"]);
    expect(store.get("thread-2").map((r) => r.taskId)).toEqual(["b"]);
    store.drop("thread-1");
    expect(store.get("thread-1")).toEqual([]);
  });

  it("opens the task a card stands for, finished or not", () => {
    expect(openTarget(toRow(child("a", "running")))).toBe("a");
    expect(openTarget(toRow(child("done", "completed")))).toBe("done");
  });

  it("returns the direct children of a task, not its whole subtree", () => {
    const kids = childrenOf(
      [
        { taskId: "a", parentTaskId: "root" },
        { taskId: "b", parentTaskId: "a" },
        { taskId: "c", parentTaskId: "a" },
        { taskId: "d", parentTaskId: "b" },
      ],
      "a",
    );
    expect(kids.map((c) => c.taskId)).toEqual(["b", "c"]);
    expect(childrenOf([{ taskId: "a", parentTaskId: "root", usage: ZERO_USAGE }], "d")).toEqual([]);
  });

  it("computes a row's parent so the rail can be walked as a tree", () => {
    expect(toRow({ taskId: "a", state: "running", parentTaskId: "root", usage: ZERO_USAGE }).parentTaskId).toBe("root");
    expect(toRow({ taskId: "b", state: "running", usage: ZERO_USAGE }).parentTaskId).toBeNull();
  });

  it("carries the child's usage through to the row", () => {
    const usage = { inputTokens: 1200, outputTokens: 340, cacheReadTokens: 5600 };
    const folded = toRow({ taskId: "a", state: "running", usage });
    expect(folded.usage).toEqual(usage);
    expect(applyChildrenUpdated([{ taskId: "b", state: "completed", usage }])[0].usage).toEqual(usage);
  });

  it("falls back to zero usage when an old daemon omits it", () => {
    // 老 daemon 不带 `usage` 字段时行仍要能渲染；零值让 `> 0` 判断自然隐藏用量。
    const bare = toRow({ taskId: "a", state: "running" } as unknown as Parameters<typeof toRow>[0]);
    expect(bare.usage).toEqual(ZERO_USAGE);
  });

  it("does not alias the caller's usage object into the row", () => {
    const usage = { inputTokens: 1, outputTokens: 2, cacheReadTokens: 3 };
    const folded = toRow({ taskId: "a", state: "running", usage });
    usage.inputTokens = 99;
    expect(folded.usage.inputTokens).toBe(1);
  });

  it("totals input plus output and leaves cache reads out of the user-facing number", () => {
    expect(totalTokens({ inputTokens: 1200, outputTokens: 340, cacheReadTokens: 5600 })).toBe(1540);
    expect(totalTokens(ZERO_USAGE)).toBe(0);
    expect(totalTokens({ inputTokens: 0, outputTokens: 7, cacheReadTokens: 0 })).toBe(7);
  });

  it("shortens a task id to its first eight characters, keeping short ids whole", () => {
    expect(shortTaskId("a31f9c20-4d1e-4f4a-9d1a-0b2c3d4e5f60")).toBe("a31f9c20");
    expect(shortTaskId("task-a")).toBe("task-a");
    expect(shortTaskId("12345678")).toBe("12345678");
    expect(shortTaskId("")).toBe("");
  });
});

describe("subagent role and resolved model", () => {
  it("carries the role and model through to the row", () => {
    const folded = toRow({
      taskId: "a",
      state: "running",
      usage: ZERO_USAGE,
      subagentRole: "explore",
      model: "gpt-4o-mini",
    });
    expect(folded.subagentRole).toBe("explore");
    expect(folded.model).toBe("gpt-4o-mini");
  });

  it("treats an old daemon's absent fields as null, not undefined", () => {
    // 老 daemon 不发这两个键；行的形状必须稳定，渲染层只按 null 判断。
    const folded = toRow({ taskId: "a", state: "running", usage: ZERO_USAGE });
    expect(folded.subagentRole).toBeNull();
    expect(folded.model).toBeNull();
    expect(toRow({ taskId: "b", state: "running", usage: ZERO_USAGE, subagentRole: null, model: null }).model).toBeNull();
  });

  it("passes an unknown future role through unchanged rather than dropping it", () => {
    const folded = toRow({ taskId: "a", state: "running", usage: ZERO_USAGE, subagentRole: "orchestrator" });
    expect(folded.subagentRole).toBe("orchestrator");
  });

  it("labels the known roles with their display names", () => {
    expect(formatSubagentRoleLabel("explore")).toBe("Explore");
    expect(formatSubagentRoleLabel("plan")).toBe("Plan");
    expect(formatSubagentRoleLabel("coding")).toBe("Coding");
    expect(formatSubagentRoleLabel("review")).toBe("Review");
    expect(formatSubagentRoleLabel("chore")).toBe("Chore");
  });

  it("capitalises an unknown role so it still reads as a badge", () => {
    expect(formatSubagentRoleLabel("orchestrator")).toBe("Orchestrator");
    // 首字母已大写的未知值不重复加冠。
    expect(formatSubagentRoleLabel("Explore")).toBe("Explore");
  });

  it("never resolves an inherited object member as a label", () => {
    // A plain-object lookup would return a function (or, for __proto__, an
    // object) here; React either drops the badge silently or throws on the
    // object child. Unknown keys must fall through to the capitalised string.
    expect(formatSubagentRoleLabel("constructor")).toBe("Constructor");
    expect(formatSubagentRoleLabel("__proto__")).toBe("__proto__");
    expect(formatSubagentRoleLabel("toString")).toBe("ToString");
  });

  it("answers null for the absence of a role", () => {
    expect(formatSubagentRoleLabel(null)).toBeNull();
    expect(formatSubagentRoleLabel(undefined as unknown as string | null)).toBeNull();
    expect(formatSubagentRoleLabel("")).toBeNull();
    expect(formatSubagentRoleLabel("   ")).toBeNull();
  });
});

describe("subagents (en)", () => {
  it("localizes the known state labels and the unknown fallback, echoing raw states", () => {
    setActiveLocale("en");
    try {
      expect(subagentState("paused")).toMatchObject({ label: "Paused", active: false });
      expect(subagentState("waiting_for_permission")).toMatchObject({
        label: "Waiting for approval",
        active: true,
      });
      expect(subagentState("completed_no_changes")).toMatchObject({
        label: "Completed, no changes",
      });
      // 未知状态原样回显；空串回落到「未知」。
      expect(subagentState("future_state")).toMatchObject({ label: "future_state" });
      expect(subagentState("").label).toBe("Unknown state");
    } finally {
      setActiveLocale("zh-CN");
    }
  });
});


describe("SubagentRailStore reactivity", () => {
  it("bumps versions and notifies only the affected thread", () => {
    const store = new SubagentRailStore();
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    const t2Spy = vi.fn();
    const unsubGlobal = store.subscribe(globalSpy);
    const unsubT1 = store.subscribeThread("thread-1", t1Spy);
    const unsubT2 = store.subscribeThread("thread-2", t2Spy);

    const v0 = store.getVersion();
    const t1v0 = store.getThreadVersion("thread-1");

    store.set("thread-1", [child("a", "running")]);
    expect(store.getVersion()).toBe(v0 + 1);
    expect(store.getThreadVersion("thread-1")).toBe(t1v0 + 1);
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(1);
    expect(t2Spy).toHaveBeenCalledTimes(0);

    store.applyNotification("thread-1", [child("a", "completed")]);
    expect(store.getVersion()).toBe(v0 + 2);
    expect(t1Spy).toHaveBeenCalledTimes(2);
    expect(t2Spy).toHaveBeenCalledTimes(0);

    unsubGlobal();
    unsubT1();
    unsubT2();
    store.set("thread-1", [child("b", "running")]);
    expect(globalSpy).toHaveBeenCalledTimes(2);
    expect(t1Spy).toHaveBeenCalledTimes(2);
    expect(store.getVersion()).toBe(v0 + 3);
  });

  it("notifies on drop only when the thread actually existed", () => {
    const store = new SubagentRailStore();
    store.set("thread-1", [child("a", "running")]);
    const globalSpy = vi.fn();
    const t1Spy = vi.fn();
    store.subscribe(globalSpy);
    store.subscribeThread("thread-1", t1Spy);

    store.drop("thread-2");
    expect(globalSpy).toHaveBeenCalledTimes(0);
    expect(t1Spy).toHaveBeenCalledTimes(0);

    store.drop("thread-1");
    expect(globalSpy).toHaveBeenCalledTimes(1);
    expect(t1Spy).toHaveBeenCalledTimes(1);
  });
});
