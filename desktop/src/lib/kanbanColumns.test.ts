import { describe, expect, it } from "vitest";

import type { KanbanCard } from "./kanbanColumns";
import {
  COLUMN_ORDER,
  COLUMN_TITLES,
  DONE_COLLAPSED_LIMIT,
  boardColumns,
  cardPrimaryTimestamp,
  cardStatusLabel,
  cardStatusMeta,
  cardDependencySummary,
  dependencyStateLabel,
  eligibleDependencyCandidates,
  filterCards,
  formatRelativeTime,
  isCardAttention,
  isWaitingOnDependencies,
  parseBoardMeta,
  parseMergeBlock,
  toCards,
  visibleDoneCards,
  getColumnTitles,
} from "./kanbanColumns";
import { setActiveLocale } from "./i18n";

describe("toCards", () => {
  it("把九种状态映射到四列", () => {
    const cards = toCards({
      cards: [
        { id: "a", state: "pre_queued" },
        { id: "b", state: "queued" },
        { id: "c", state: "running" },
        { id: "d", state: "needs_you" },
        { id: "e", state: "awaiting_merge" },
        { id: "f", state: "merge_queued" },
        { id: "g", state: "done" },
        { id: "h", state: "failed" },
        { id: "i", state: "cancelled" },
      ],
    });
    expect(cards.map((c) => [c.id, c.column])).toEqual([
      ["a", "queued"],
      ["b", "queued"],
      ["c", "doing"],
      ["d", "needDecision"],
      ["e", "needDecision"],
      ["f", "doing"],
      ["g", "done"],
      ["h", "done"],
      ["i", "done"],
    ]);
  });

  it("不认识的状态进 doing，绝不进 done", () => {
    const cards = toCards({ cards: [{ id: "x", state: "brand_new_state" }] });
    expect(cards[0].column).toBe("doing");
  });

  it("标题回落：title → spec 文件名 → id", () => {
    const cards = toCards({
      cards: [
        { id: "a", title: "有标题", state: "queued" },
        { id: "b", spec_path: "/w/specs/login.spec.md", state: "queued" },
        { id: "c", state: "queued" },
      ],
    });
    expect(cards.map((c) => c.title)).toEqual(["有标题", "login.spec.md", "c"]);
  });

  it("thread_id 映到 threadId，stale 透传", () => {
    const cards = toCards({
      cards: [{ id: "a", state: "running", thread_id: "t-1", stale: true }],
    });
    expect(cards[0].threadId).toBe("t-1");
    expect(cards[0].stale).toBe(true);
  });

  it("保留原始 state，并按它归类", () => {
    const cards = toCards({
      cards: [
        { id: "m", state: "awaiting_merge" },
        { id: "q", state: "merge_queued" },
      ],
    });
    expect(cards.map((c) => [c.state, c.column])).toEqual([
      ["awaiting_merge", "needDecision"],
      ["merge_queued", "doing"],
    ]);
  });

  it("缺失或非法 state 归为空串，仍落进 doing", () => {
    const cards = toCards({ cards: [{ id: "x" }, { id: "y", state: 42 }] });
    expect(cards.map((c) => c.state)).toEqual(["", ""]);
    expect(cards.map((c) => c.column)).toEqual(["doing", "doing"]);
  });

  it("merging 只认 true，其余一律 false", () => {
    const cards = toCards({
      cards: [
        { id: "a", state: "running", merging: true },
        { id: "b", state: "running", merging: "true" },
        { id: "c", state: "running", merging: 1 },
        { id: "d", state: "running" },
      ],
    });
    expect(cards.map((c) => c.merging)).toEqual([true, false, false, false]);
  });

  it("resume_pending 只认 true，其余一律 false", () => {
    const cards = toCards({
      cards: [
        { id: "a", state: "running", resume_pending: true },
        { id: "b", state: "running", resume_pending: false },
        { id: "c", state: "running", resume_pending: "true" },
        { id: "d", state: "running" },
      ],
    });
    expect(cards.map((c) => c.resumePending)).toEqual([true, false, false, false]);
  });

  it("merge_queue_position 只保留正整数，并映到 mergeQueuePosition", () => {
    const cards = toCards({
      cards: [
        { id: "a", state: "merge_queued", merge_queue_position: 1 },
        { id: "b", state: "merge_queued", merge_queue_position: 2 },
      ],
    });
    expect(cards.map((c) => c.mergeQueuePosition)).toEqual([1, 2]);
  });

  it.each([
    ["缺失", undefined],
    ["null", null],
    ["0", 0],
    ["负数", -1],
    ["小数", 1.5],
    ["字符串", "2"],
    ["布尔", true],
    ["NaN", Number.NaN],
  ])("merge_queue_position 为%s时记为 undefined", (_label, value) => {
    const card: Record<string, unknown> = { id: "a", state: "merge_queued" };
    if (value !== undefined) card.merge_queue_position = value;
    expect(toCards({ cards: [card] })[0].mergeQueuePosition).toBeUndefined();
  });

  it("解析 enqueued_at 与 terminal_at，空白或非字符串归为 undefined", () => {
    const cards = toCards({
      cards: [
        {
          id: "a",
          state: "done",
          enqueued_at: "2026-11-29T09:00:00+08:00",
          terminal_at: "2026-11-29T10:00:00+08:00",
        },
        {
          id: "b",
          state: "done",
          enqueued_at: "   ",
          terminal_at: null,
        },
        {
          id: "c",
          state: "done",
          enqueued_at: 123,
          terminal_at: false,
        },
      ],
    });
    expect(cards.map((c) => [c.enqueuedAt, c.terminalAt])).toEqual([
      ["2026-11-29T09:00:00+08:00", "2026-11-29T10:00:00+08:00"],
      [undefined, undefined],
      [undefined, undefined],
    ]);
  });

  it("不认识的形状返回空数组，而不是抛错", () => {
    expect(toCards(null)).toEqual([]);
    expect(toCards({})).toEqual([]);
    expect(toCards({ cards: "nope" })).toEqual([]);
    expect(toCards({ cards: [{ id: 1, state: "queued" }] })).toEqual([]);
  });
});

describe("boardColumns", () => {
  it("四列顺序与标题固定", () => {
    expect(COLUMN_ORDER).toEqual(["queued", "doing", "needDecision", "done"]);
    expect(COLUMN_TITLES.doing).toBe("进行中");
    expect(COLUMN_TITLES.needDecision).toBe("待处理");
  });

  it("同一列内保持看板给的顺序（不重排）", () => {
    const cards = toCards({
      cards: [
        { id: "z", state: "queued" },
        { id: "a", state: "queued" },
      ],
    });
    expect(boardColumns(cards).queued.map((c) => c.id)).toEqual(["z", "a"]);
  });

  it("空输入给出四个空列", () => {
    const columns = boardColumns([]);
    expect(Object.keys(columns).sort()).toEqual(
      ["doing", "done", "needDecision", "queued"].sort(),
    );
    expect(columns.queued).toEqual([]);
  });

  it("done 列按 terminal_at 倒序（最新完成在前），跨时区按绝对时刻比较", () => {
    const cards = toCards({
      cards: [
        { id: "old", state: "done", terminal_at: "2026-11-29T10:00:00+08:00" }, // 02:00 UTC
        { id: "newest", state: "failed", terminal_at: "2026-11-29T03:00:00Z" }, // 03:00 UTC
        { id: "mid", state: "cancelled", terminal_at: "2026-11-29T10:30:00+08:00" }, // 02:30 UTC
      ],
    });
    expect(boardColumns(cards).done.map((c) => c.id)).toEqual([
      "newest",
      "mid",
      "old",
    ]);
  });

  it("done 列缺少或非法 terminal_at 时回退到 enqueued_at，且有时间的排在无时间之前", () => {
    const cards = toCards({
      cards: [
        { id: "no-time-1", state: "done" },
        { id: "enqueued-only", state: "done", enqueued_at: "2026-11-29T11:00:00+08:00" },
        {
          id: "invalid-terminal",
          state: "done",
          enqueued_at: "2026-11-29T11:30:00+08:00",
          terminal_at: "not-a-timestamp",
        },
        { id: "with-terminal", state: "done", enqueued_at: "2026-11-29T09:00:00+08:00", terminal_at: "2026-11-29T12:00:00+08:00" },
        { id: "no-time-2", state: "done" },
      ],
    });
    expect(boardColumns(cards).done.map((c) => c.id)).toEqual([
      "with-terminal",
      "invalid-terminal",
      "enqueued-only",
      "no-time-2",
      "no-time-1",
    ]);
  });

  it("旧 daemon 无时间字段时，done 列按原顺序倒序兜底（后入队在前）", () => {
    const cards = toCards({
      cards: [
        { id: "first", state: "done" },
        { id: "second", state: "done" },
        { id: "third", state: "done" },
      ],
    });
    expect(boardColumns(cards).done.map((c) => c.id)).toEqual([
      "third",
      "second",
      "first",
    ]);
  });
});

describe("visibleDoneCards", () => {
  const makeDone = (count: number) =>
    toCards({
      cards: Array.from({ length: count }, (_, i) => ({
        id: `d-${i + 1}`,
        state: "done",
      })),
    });

  it("默认上限为 10", () => {
    expect(DONE_COLLAPSED_LIMIT).toBe(10);
  });

  it("未超过 10 张时折叠与展开返回全部", () => {
    const empty = makeDone(0);
    expect(visibleDoneCards(empty, false)).toEqual([]);
    const ten = makeDone(10);
    expect(visibleDoneCards(ten, false)).toHaveLength(10);
    expect(visibleDoneCards(ten, true)).toHaveLength(10);
  });

  it("超过 10 张时折叠返回前 10 张，展开返回全部", () => {
    const eleven = makeDone(11);
    expect(visibleDoneCards(eleven, false).map((c) => c.id)).toEqual(
      eleven.slice(0, 10).map((c) => c.id),
    );
    expect(visibleDoneCards(eleven, true)).toHaveLength(11);
  });
});

describe("parseMergeBlock", () => {
  it("没有 merge_attempt 也没有阻塞原因时返回 null", () => {
    expect(parseMergeBlock({ cards: [] })).toBeNull();
    expect(parseMergeBlock({ cards: [], merge_attempt: null })).toBeNull();
    expect(
      parseMergeBlock({ cards: [], merge_blocked_reason: null }),
    ).toBeNull();
    expect(parseMergeBlock(null)).toBeNull();
    expect(parseMergeBlock("nope")).toBeNull();
  });

  it("进行中的合并（pending / accepted）不是阻塞", () => {
    for (const phase of ["pending", "accepted"]) {
      expect(
        parseMergeBlock({
          merge_attempt: { phase, card_id: "c1", action_id: "a1" },
        }),
      ).toBeNull();
    }
  });

  it("uncertain 时给出可解锁的坐标与原因", () => {
    expect(
      parseMergeBlock({
        merge_attempt: {
          phase: "uncertain",
          card_id: "c1",
          action_id: "act-1",
          thread_id: "t-1",
          reason: "merge session unloaded while main repo still has MERGE_HEAD",
        },
      }),
    ).toEqual({
      kind: "uncertain",
      cardId: "c1",
      actionId: "act-1",
      threadId: "t-1",
      reason: "merge session unloaded while main repo still has MERGE_HEAD",
    });
  });

  it("uncertain 但缺 card_id 或 action_id 时退化为 null（不能交半个坐标出去）", () => {
    expect(
      parseMergeBlock({
        merge_attempt: { phase: "uncertain", action_id: "a1" },
      }),
    ).toBeNull();
    expect(
      parseMergeBlock({ merge_attempt: { phase: "uncertain", card_id: "c1" } }),
    ).toBeNull();
    expect(
      parseMergeBlock({
        merge_attempt: { phase: "uncertain", card_id: "  ", action_id: "a1" },
      }),
    ).toBeNull();
  });

  it("uncertain 没有 reason / thread_id 时两个字段都缺省，不写空串", () => {
    const block = parseMergeBlock({
      merge_attempt: { phase: "uncertain", card_id: "c1", action_id: "a1" },
    });
    expect(block).toEqual({
      kind: "uncertain",
      cardId: "c1",
      actionId: "a1",
      threadId: undefined,
      reason: undefined,
    });
  });

  it("merge_blocked_reason 给出不可自动处理的 corrupt", () => {
    expect(
      parseMergeBlock({
        merge_blocked_reason: "the merge attempt record is corrupt",
      }),
    ).toEqual({
      kind: "corrupt",
      reason: "the merge attempt record is corrupt",
    });
    // 空白字符串不算阻塞。
    expect(parseMergeBlock({ merge_blocked_reason: "   " })).toBeNull();
  });

  it("两者同时出现时优先给可解锁的 uncertain", () => {
    expect(
      parseMergeBlock({
        merge_attempt: { phase: "uncertain", card_id: "c1", action_id: "a1" },
        merge_blocked_reason: "an orphan holder is still on disk",
      })?.kind,
    ).toBe("uncertain");
  });
});

describe("cardStatusLabel", () => {
  const cardOf = (overrides: Partial<KanbanCard>): KanbanCard => ({
    id: "c1",
    title: "测试卡",
    state: "running",
    column: "doing",
    kind: "implementation",
    stale: false,
    merging: false,
    dependsOn: [],
    dependencyItems: [],
    blockedBy: [],
    dependents: [],
    ...overrides,
  });

  it("覆盖全部九种状态与 merging / stale / mergeQueuePosition 组合", () => {
    expect(cardStatusLabel(cardOf({ state: "running", merging: true }))).toBe("合并中");
    expect(
      cardStatusLabel(cardOf({ state: "merge_queued", mergeQueuePosition: 2 })),
    ).toBe("合并队列 #2");
    expect(cardStatusLabel(cardOf({ state: "merge_queued" }))).toBe("合并排队中");
    expect(cardStatusLabel(cardOf({ state: "pre_queued", column: "queued" }))).toBe(
      "待入队",
    );
    expect(cardStatusLabel(cardOf({ state: "queued", column: "queued" }))).toBe("排队中");
    expect(cardStatusLabel(cardOf({ state: "running" }))).toBe("执行中");
    expect(cardStatusLabel(cardOf({ state: "running", stale: true }))).toBe(
      "执行中 · 已失联",
    );
    expect(
      cardStatusLabel(cardOf({ state: "needs_you", column: "needDecision" })),
    ).toBe("需要处理");
    expect(
      cardStatusLabel(cardOf({ state: "awaiting_merge", column: "needDecision" })),
    ).toBe("待合并");
    expect(cardStatusLabel(cardOf({ state: "done", column: "done" }))).toBe("已完成");
    expect(cardStatusLabel(cardOf({ state: "failed", column: "done" }))).toBe("失败");
    expect(cardStatusLabel(cardOf({ state: "cancelled", column: "done" }))).toBe(
      "已取消",
    );
    expect(cardStatusLabel(cardOf({ state: "unknown_future_state" }))).toBe("进行中");
    expect(
      cardStatusLabel(cardOf({ state: "unknown_future_state", stale: true })),
    ).toBe("进行中 · 已失联");
  });
});

describe("extended card fields & board meta", () => {
  it("parses all backend card metadata fields with safe defaults", () => {
    const cards = toCards({
      cards: [
        {
          id: "c1",
          title: "Merge feature",
          state: "failed",
          kind: "merge",
          spec_path: "docs/spec.md",
          plan_path: "docs/plan.md",
          workdir: "/repo/.worktrees/kanban/c1",
          thread_id: "t-exec",
          origin_thread_id: "t-origin",
          source: "kanban/feat",
          base: "main",
          origin_card: "c0",
          detail: "merge conflict in App.tsx",
          enqueued_at: "2026-12-04T09:00:00Z",
          merge_queued_at: "2026-12-04T09:30:00Z",
          terminal_at: "2026-12-04T10:00:00Z",
          session_observation: "not_loaded",
          observed_at: "2026-12-04T09:50:00Z",
          last_alive_at: "2026-12-04T09:40:00Z",
          stale: true,
        },
        { id: "c2", state: "queued" },
      ],
    });
    expect(cards[0]).toMatchObject({
      id: "c1",
      kind: "merge",
      specPath: "docs/spec.md",
      planPath: "docs/plan.md",
      workdir: "/repo/.worktrees/kanban/c1",
      threadId: "t-exec",
      originThreadId: "t-origin",
      source: "kanban/feat",
      base: "main",
      originCard: "c0",
      detail: "merge conflict in App.tsx",
      mergeQueuedAt: "2026-12-04T09:30:00Z",
      sessionObservation: "not_loaded",
      observedAt: "2026-12-04T09:50:00Z",
      lastAliveAt: "2026-12-04T09:40:00Z",
    });
    expect(cards[1].kind).toBe("implementation");
    expect(cards[1].sessionObservation).toBeUndefined();
  });

  it("parses top-level launch_blocked, drain, and conflicts safely", () => {
    expect(parseBoardMeta(null)).toEqual({ conflicts: [] });
    expect(
      parseBoardMeta({
        launch_blocked: "missing skill: brainstorming",
        drain: { state: "draining", phase: "waiting_idle" },
        conflicts: [
          { name: "brainstorming", paths: ["/a/SKILL.md", "/b/SKILL.md"] },
          { name: "", paths: [] },
        ],
      }),
    ).toEqual({
      launchBlocked: "missing skill: brainstorming",
      drain: { state: "draining", phase: "waiting_idle" },
      conflicts: [{ name: "brainstorming", paths: ["/a/SKILL.md", "/b/SKILL.md"] }],
    });
  });

  it("computes cardStatusMeta tone and needsAttention accurately", () => {
    const cards = toCards({
      cards: [
        { id: "1", state: "done" },
        { id: "2", state: "failed" },
        { id: "3", state: "awaiting_merge" },
        { id: "4", state: "running", stale: true },
        { id: "5", state: "running", merging: true },
        { id: "6", state: "cancelled" },
      ],
    });
    expect(cardStatusMeta(cards[0])).toEqual({ label: "已完成", tone: "success", needsAttention: false });
    expect(cardStatusMeta(cards[1])).toEqual({ label: "失败", tone: "danger", needsAttention: true });
    expect(cardStatusMeta(cards[2])).toEqual({ label: "待合并", tone: "warning", needsAttention: true });
    expect(cardStatusMeta(cards[3])).toEqual({ label: "执行中 · 已失联", tone: "warning", needsAttention: true });
    expect(cardStatusMeta(cards[4])).toEqual({ label: "合并中", tone: "info", needsAttention: false });
    expect(cardStatusMeta(cards[5])).toEqual({ label: "已取消", tone: "neutral", needsAttention: false });
    expect(isCardAttention(cards[1])).toBe(true);
    expect(isCardAttention(cards[0])).toBe(false);
  });

  it("filters cards by query and attention flag", () => {
    const cards = toCards({
      cards: [
        { id: "a", title: "Fix login", state: "done" },
        { id: "b", title: "Refactor cache", state: "failed", detail: "OOM in worker" },
        { id: "c", title: "Add search", state: "awaiting_merge" },
      ],
    });
    expect(filterCards(cards, "", false)).toHaveLength(3);
    expect(filterCards(cards, "", true).map((c) => c.id)).toEqual(["b", "c"]);
    expect(filterCards(cards, "oom", false).map((c) => c.id)).toEqual(["b"]);
    expect(filterCards(cards, "待合并", true).map((c) => c.id)).toEqual(["c"]);
  });

  it("formats relative timestamps and picks primary timestamp by state", () => {
    const now = Date.parse("2026-12-04T12:00:00Z");
    expect(formatRelativeTime(undefined, now)).toBeNull();
    expect(formatRelativeTime("invalid", now)).toBeNull();
    expect(formatRelativeTime("2026-12-04T11:59:30Z", now)).toBe("刚刚");
    expect(formatRelativeTime("2026-12-04T11:45:00Z", now)).toBe("15 分钟前");
    expect(formatRelativeTime("2026-12-04T09:00:00Z", now)).toBe("3 小时前");
    expect(formatRelativeTime("2026-12-01T12:00:00Z", now)).toBe("3 天前");
    expect(formatRelativeTime("2026-10-01T12:00:00Z", now)).toBe("2026-10-01");

    const [doneCard] = toCards({
      cards: [{ id: "d", state: "done", enqueued_at: "2026-12-04T08:00:00Z", terminal_at: "2026-12-04T10:00:00Z" }],
    });
    expect(cardPrimaryTimestamp(doneCard)).toBe("2026-12-04T10:00:00Z");
  });
});

describe("localization", () => {
  it("localizes column titles, status labels, and relative time", () => {
    setActiveLocale("en");
    try {
      expect(getColumnTitles()).toEqual({
        queued: "Queued",
        doing: "In progress",
        needDecision: "Needs attention",
        done: "Done",
      });
      const cardOf = (patch: Partial<KanbanCard>): KanbanCard => ({
        id: "c",
        title: "t",
        state: "queued",
        column: "queued",
        kind: "implementation",
        stale: false,
        merging: false,
        dependsOn: [],
        dependencyItems: [],
        blockedBy: [],
        dependents: [],
        ...patch,
      });
      expect(cardStatusLabel(cardOf({ state: "running", merging: true }))).toBe("Merging");
      expect(cardStatusLabel(cardOf({ state: "merge_queued", mergeQueuePosition: 2 }))).toBe(
        "Merge queue #2",
      );
      expect(cardStatusLabel(cardOf({ state: "merge_queued" }))).toBe("In merge queue");
      expect(cardStatusLabel(cardOf({ state: "awaiting_merge" }))).toBe("Awaiting merge");
      expect(
        cardStatusLabel(cardOf({ state: "running", stale: true })),
      ).toBe("Running · lost contact");
      const now = Date.parse("2026-12-04T12:00:00Z");
      expect(formatRelativeTime("2026-12-04T11:59:30Z", now)).toBe("Just now");
      expect(formatRelativeTime("2026-12-04T11:45:00Z", now)).toBe("15 min ago");
      expect(formatRelativeTime("2026-12-04T09:00:00Z", now)).toBe("3 hr ago");
    } finally {
      setActiveLocale("zh-CN");
    }
  });
});

describe("card dependencies", () => {
  it("toCards parses depends_on, dependency_items, blocked_by and dependents", () => {
    const [card] = toCards({
      cards: [
        {
          id: "b",
          title: "Card B",
          state: "queued",
          depends_on: ["a", "gone"],
          dependency_items: [
            {
              id: "a",
              title: "Card A",
              state: "done",
              archived: true,
              status: "satisfied",
            },
            {
              id: "gone",
              title: "",
              state: null,
              archived: false,
              status: "missing",
            },
          ],
          blocked_by: [
            { id: "gone", title: "", state: null, reason: "missing" },
          ],
          dependents: [{ id: "c", title: "Card C", state: "queued" }],
        },
      ],
    });
    expect(card.dependsOn).toEqual(["a", "gone"]);
    expect(card.dependencyItems).toEqual([
      {
        id: "a",
        title: "Card A",
        state: "done",
        archived: true,
        status: "satisfied",
      },
      {
        id: "gone",
        title: "",
        state: null,
        archived: false,
        status: "missing",
      },
    ]);
    expect(card.blockedBy).toEqual([
      { id: "gone", title: "", state: null, reason: "missing" },
    ]);
    expect(card.dependents).toEqual([
      { id: "c", title: "Card C", state: "queued" },
    ]);
  });

  it("toCards defaults every dependency field to [] when the daemon omits them", () => {
    const [card] = toCards({ cards: [{ id: "a", state: "queued" }] });
    expect(card.dependsOn).toEqual([]);
    expect(card.dependencyItems).toEqual([]);
    expect(card.blockedBy).toEqual([]);
    expect(card.dependents).toEqual([]);
  });

  it("drops malformed dependency entries instead of inventing values", () => {
    const [card] = toCards({
      cards: [
        {
          id: "a",
          state: "queued",
          depends_on: ["ok", 7, ""],
          blocked_by: [
            { id: "ok", title: "Ok", state: "running", reason: "waiting" },
            { id: "bad", reason: "not-a-status" },
            null,
          ],
          dependents: [{ id: "d", title: "D", state: "queued" }, {}],
        },
      ],
    });
    expect(card.dependsOn).toEqual(["ok"]);
    expect(card.blockedBy).toEqual([
      { id: "ok", title: "Ok", state: "running", reason: "waiting" },
    ]);
    expect(card.dependents).toEqual([{ id: "d", title: "D", state: "queued" }]);
  });

  const cardOf = (patch: Partial<KanbanCard>): KanbanCard => ({
    id: "c",
    title: "t",
    state: "queued",
    column: "queued",
    kind: "implementation",
    stale: false,
    merging: false,
    dependsOn: [],
    dependencyItems: [],
    blockedBy: [],
    dependents: [],
    ...patch,
  });

  it("distinguishes ready, waiting and abnormal queued sub-states", () => {
    // 就绪：没有未满足前置，维持「排队中」+ 中性色。
    expect(cardStatusMeta(cardOf({}))).toEqual({
      label: "排队中",
      tone: "neutral",
      needsAttention: false,
    });

    // 等待前置：全为 waiting，文案改为「等待前置」，仍是 neutral、不打扰用户。
    expect(
      cardStatusMeta(
        cardOf({
          blockedBy: [
            { id: "a", title: "A", state: "running", reason: "waiting" },
          ],
        }),
      ),
    ).toEqual({ label: "等待前置", tone: "neutral", needsAttention: false });

    // 单一异常原因精确提示，红色，需要关注。
    expect(
      cardStatusMeta(
        cardOf({
          blockedBy: [
            { id: "a", title: "A", state: "failed", reason: "failed" },
          ],
        }),
      ),
    ).toEqual({ label: "前置已失败", tone: "danger", needsAttention: true });
    expect(
      cardStatusMeta(
        cardOf({
          blockedBy: [
            { id: "a", title: "A", state: "cancelled", reason: "cancelled" },
          ],
        }),
      ).label,
    ).toBe("前置已取消");
    expect(
      cardStatusMeta(
        cardOf({
          blockedBy: [
            { id: "a", title: "A", state: null, reason: "missing" },
          ],
        }),
      ),
    ).toEqual({ label: "前置已删除", tone: "danger", needsAttention: true });

    // 异常优先于等待：混合时统一说「前置异常」。
    expect(
      cardStatusMeta(
        cardOf({
          blockedBy: [
            { id: "a", title: "A", state: "running", reason: "waiting" },
            { id: "b", title: "B", state: "failed", reason: "failed" },
          ],
        }),
      ),
    ).toEqual({ label: "前置异常", tone: "danger", needsAttention: true });
    expect(
      cardStatusMeta(
        cardOf({
          blockedBy: [
            { id: "a", title: "A", state: "failed", reason: "failed" },
            { id: "b", title: "B", state: "cancelled", reason: "cancelled" },
          ],
        }),
      ).label,
    ).toBe("前置异常");

    // 两条都 `failed`：异常原因只有一种，精确措辞不必退化成「前置异常」。
    expect(
      cardStatusMeta(
        cardOf({
          blockedBy: [
            { id: "a", title: "A", state: "failed", reason: "failed" },
            { id: "b", title: "B", state: "failed", reason: "failed" },
          ],
        }),
      ),
    ).toEqual({ label: "前置已失败", tone: "danger", needsAttention: true });
  });

  it("keeps non-queued states unaffected by blocked_by", () => {
    const blocked = [
      { id: "a", title: "A", state: "failed" as const, reason: "failed" as const },
    ];
    expect(cardStatusMeta(cardOf({ state: "running", column: "doing", blockedBy: blocked }))).toEqual({
      label: "执行中",
      tone: "info",
      needsAttention: false,
    });
  });

  it("summarises waiting dependencies with the spec copy patterns", () => {
    expect(cardDependencySummary(cardOf({}))).toBeNull();

    const one = cardDependencySummary(
      cardOf({
        blockedBy: [
          { id: "a", title: "Card A", state: "running", reason: "waiting" },
        ],
      }),
    );
    expect(one).toEqual({
      text: "等「Card A」合并",
      tooltip: "Card A：执行中",
      abnormal: false,
    });

    const many = cardDependencySummary(
      cardOf({
        blockedBy: [
          { id: "a", title: "Card A", state: "running", reason: "waiting" },
          { id: "b", title: "Card B", state: "queued", reason: "waiting" },
          { id: "c", title: "Card C", state: "awaiting_merge", reason: "waiting" },
        ],
      }),
    );
    // 规格 §4.1.2：N 是未满足前置的**总数**（3 项），不是「除首项外还有几项」。
    expect(many?.text).toBe("等「Card A」等 3 项合并");
    expect(many?.abnormal).toBe(false);
    expect(many?.tooltip).toContain("Card A：执行中");
    expect(many?.tooltip).toContain("Card B：排队中");
    expect(many?.tooltip).toContain("Card C：待合并");
  });

  it("summarises abnormal dependencies with the abnormal entry first", () => {
    const mixed = cardDependencySummary(
      cardOf({
        blockedBy: [
          { id: "a", title: "Card A", state: "running", reason: "waiting" },
          { id: "b", title: "Card B", state: "failed", reason: "failed" },
        ],
      }),
    );
    expect(mixed).toEqual({
      text: "前置「Card B」已失败，另等 1 项",
      tooltip: "Card B：失败\nCard A：执行中",
      abnormal: true,
    });

    const single = cardDependencySummary(
      cardOf({
        blockedBy: [
          { id: "c", title: "Card C", state: null, reason: "missing" },
        ],
      }),
    );
    expect(single?.text).toBe("前置「Card C」已删除");
    expect(single?.abnormal).toBe(true);
  });

  it("offers only legal dependency candidates", () => {
    const cards = toCards({
      cards: [
        { id: "a", title: "A", state: "queued" },
        { id: "b", title: "B", state: "queued", depends_on: ["a"] },
        {
          id: "c",
          title: "C",
          state: "queued",
          depends_on: ["b"],
        },
        { id: "idea", title: "Idea", state: "pre_queued" },
        { id: "done", title: "Done", state: "done" },
        { id: "free", title: "Free", state: "queued" },
      ],
    });
    const byId = (id: string) => cards.find((card) => card.id === id)!;

    // 编辑 A：B→A、C→B 会让传递闭包成环，B、C 都必须被排除；`free` 没有出边，
    // 仍是合法候选（成环只取决于候选能否走回本卡）。
    expect(
      eligibleDependencyCandidates(byId("a"), cards).map((card) => card.id),
    ).toEqual(["done", "free"]);

    // 编辑 C：A 可加为前置；B 已在 C 的 dependsOn 里，自身与 pre_queued 被排除。
    expect(
      eligibleDependencyCandidates(byId("c"), cards).map((card) => card.id),
    ).toEqual(["a", "done", "free"]);

    // 已有依赖不重复出现在候选里：A 已在前置中，C 会成环，只剩 done 与 free。
    expect(
      eligibleDependencyCandidates(byId("b"), cards).map((card) => card.id),
    ).toEqual(["done", "free"]);
  });
});

describe("isWaitingOnDependencies", () => {
  it("只有 queued 卡才算「等待前置」：非 queued 即使带着陈旧的 blockedBy 也不算", () => {
    const [queued, running, merging] = toCards({
      cards: [
        {
          id: "q",
          title: "排队等前置",
          state: "queued",
          blocked_by: [{ id: "a", title: "A", state: "running", reason: "waiting" }],
        },
        {
          id: "r",
          title: "执行中",
          state: "running",
          blocked_by: [{ id: "a", title: "A", state: "running", reason: "waiting" }],
        },
        {
          id: "m",
          title: "合并中",
          state: "running",
          merging: true,
          blocked_by: [{ id: "a", title: "A", state: "running", reason: "waiting" }],
        },
      ],
    });

    expect(isWaitingOnDependencies(queued)).toBe(true);
    // 状态行说「执行中 / 合并中」时，旁边挂一个等前置的链条图标自相矛盾。
    expect(isWaitingOnDependencies(running)).toBe(false);
    expect(isWaitingOnDependencies(merging)).toBe(false);
  });
});

describe("dependencyStateLabel", () => {
  it("下游卡片即使是终态也说出真实状态，而不是一律「等待前置」", () => {
    setActiveLocale("zh-CN");
    // 下游行传 status: "waiting"，但终态卡的 state 必须优先于这个占位原因；
    // 否则一张已完成的卡会被说成「等待前置」，读起来像它还卡着别人。
    expect(dependencyStateLabel({ state: "done", status: "waiting" })).toBe("已完成");
    expect(dependencyStateLabel({ state: "failed", status: "waiting" })).toBe("失败");
    expect(dependencyStateLabel({ state: "cancelled", status: "waiting" })).toBe("已取消");
    // 进行中的状态照旧。
    expect(dependencyStateLabel({ state: "running", status: "waiting" })).toBe("执行中");
    // 未知 state 才回落到通用文案。
    expect(dependencyStateLabel({ state: "mystery", status: "waiting" })).toBe("等待前置");
  });

  it("派生原因优先于卡片状态", () => {
    setActiveLocale("zh-CN");
    expect(dependencyStateLabel({ state: "done", status: "satisfied" })).toBe("已完成");
    expect(dependencyStateLabel({ state: "running", status: "failed" })).toBe("失败");
    expect(dependencyStateLabel({ state: null, status: "missing" })).toBe("已删除");
  });
});
