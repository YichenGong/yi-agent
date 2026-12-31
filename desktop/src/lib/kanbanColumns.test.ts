import { describe, expect, it } from "vitest";

import type {
  KanbanBlockedByEntry,
  KanbanCard,
  KanbanDependencyStatus,
} from "./kanbanColumns";
import {
  COLUMN_ORDER,
  COLUMN_TITLES,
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
    const rows = [
      ["pre_queued", "queued"],
      ["queued", "queued"],
      ["running", "doing"],
      ["needs_you", "needDecision"],
      ["awaiting_merge", "needDecision"],
      ["merge_queued", "doing"],
      ["done", "done"],
      ["failed", "done"],
      ["cancelled", "done"],
    ] as const;
    for (const [state, column] of rows) {
      const cards = toCards({ cards: [{ id: state, state }] });
      expect(cards.map((c) => [c.id, c.column])).toEqual([[state, column]]);
    }
  });

  it("不认识的状态进 doing，绝不进 done", () => {
    const cards = toCards({ cards: [{ id: "x", state: "brand_new_state" }] });
    expect(cards[0].column).toBe("doing");
  });

  it("maps backend fields: title fallback, thread_id, stale, merging, timestamps", () => {
    const rows: Array<{ label: string; input: Record<string, unknown>; expected: Partial<KanbanCard> }> = [
      { label: "title explicit", input: { id: "a", title: "有标题", state: "queued" }, expected: { title: "有标题" } },
      {
        label: "title falls back to spec filename",
        input: { id: "b", spec_path: "/w/specs/login.spec.md", state: "queued" },
        expected: { title: "login.spec.md" },
      },
      { label: "title falls back to id", input: { id: "c", state: "queued" }, expected: { title: "c" } },
      {
        label: "thread_id maps to threadId and stale passes through",
        input: { id: "d", state: "running", thread_id: "t-1", stale: true },
        expected: { threadId: "t-1", stale: true },
      },
      { label: "merging true", input: { id: "e", state: "running", merging: true }, expected: { merging: true } },
      { label: "merging string", input: { id: "f", state: "running", merging: "true" }, expected: { merging: false } },
      { label: "merging number", input: { id: "g", state: "running", merging: 1 }, expected: { merging: false } },
      { label: "merging missing", input: { id: "h", state: "running" }, expected: { merging: false } },
      {
        label: "merge_queue_position maps positive int",
        input: { id: "i", state: "merge_queued", merge_queue_position: 2 },
        expected: { mergeQueuePosition: 2 },
      },
      {
        label: "preserves awaiting_merge state and classifies into needDecision",
        input: { id: "m1", state: "awaiting_merge" },
        expected: { state: "awaiting_merge", column: "needDecision" },
      },
      {
        label: "missing state falls back to empty string and doing column",
        input: { id: "m2" },
        expected: { state: "", column: "doing" },
      },
      {
        label: "non-string state falls back to empty string and doing column",
        input: { id: "m3", state: 42 },
        expected: { state: "", column: "doing" },
      },
      {
        label: "enqueued_at and terminal_at parse strings",
        input: {
          id: "j",
          state: "done",
          enqueued_at: "2026-11-29T09:00:00+08:00",
          terminal_at: "2026-11-29T10:00:00+08:00",
        },
        expected: { enqueuedAt: "2026-11-29T09:00:00+08:00", terminalAt: "2026-11-29T10:00:00+08:00" },
      },
      {
        label: "blank timestamps are dropped",
        input: { id: "k", state: "done", enqueued_at: "   ", terminal_at: null },
        expected: { enqueuedAt: undefined, terminalAt: undefined },
      },
      {
        label: "non-string timestamps are dropped",
        input: { id: "l", state: "done", enqueued_at: 123, terminal_at: false },
        expected: { enqueuedAt: undefined, terminalAt: undefined },
      },
    ];
    for (const { label, input, expected } of rows) {
      const [card] = toCards({ cards: [input] });
      for (const [key, value] of Object.entries(expected)) {
        expect(card[key as keyof KanbanCard], `${label}: ${key}`).toEqual(value);
      }
    }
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

  it("merge_queue_position 非正整数时记为 undefined", () => {
    const cases: Array<[string, unknown]> = [
      ["缺失", undefined],
      ["null", null],
      ["0", 0],
      ["负数", -1],
      ["小数", 1.5],
      ["字符串", "2"],
      ["布尔", true],
      ["NaN", Number.NaN],
    ];
    for (const [label, value] of cases) {
      const card: Record<string, unknown> = { id: "a", state: "merge_queued" };
      if (value !== undefined) card.merge_queue_position = value;
      expect(toCards({ cards: [card] })[0].mergeQueuePosition, label).toBeUndefined();
    }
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

  it("done 列排序: 按 terminal_at 倒序、非法时间回退 enqueued_at、无时间时原序倒序兜底", () => {
    const cases: Array<{ label: string; cards: Array<Record<string, unknown>>; expected: string[] }> = [
      {
        label: "done 列按 terminal_at 倒序（最新完成在前），跨时区按绝对时刻比较",
        cards: [
          { id: "old", state: "done", terminal_at: "2026-11-29T10:00:00+08:00" }, // 02:00 UTC
          { id: "newest", state: "failed", terminal_at: "2026-11-29T03:00:00Z" }, // 03:00 UTC
          { id: "mid", state: "cancelled", terminal_at: "2026-11-29T10:30:00+08:00" }, // 02:30 UTC
        ],
        expected: ["newest", "mid", "old"],
      },
      {
        label: "done 列缺少或非法 terminal_at 时回退到 enqueued_at，且有时间的排在无时间之前",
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
        expected: ["with-terminal", "invalid-terminal", "enqueued-only", "no-time-2", "no-time-1"],
      },
      {
        label: "旧 daemon 无时间字段时，done 列按原顺序倒序兜底（后入队在前）",
        cards: [
          { id: "first", state: "done" },
          { id: "second", state: "done" },
          { id: "third", state: "done" },
        ],
        expected: ["third", "second", "first"],
      },
    ];
    for (const { label, cards, expected } of cases) {
      expect(boardColumns(toCards({ cards })).done.map((c) => c.id), label).toEqual(expected);
    }
  });

  it("doing 列稳定排序: running → merging → merge_queued 按队列号升序", () => {
    const cards = toCards({
      cards: [
        { id: "mq-3", state: "merge_queued", merge_queue_position: 3 },
        { id: "running-a", state: "running" },
        { id: "mq-1", state: "merge_queued", merge_queue_position: 1 },
        { id: "merging-x", state: "running", merging: true },
        { id: "running-b", state: "running" },
        { id: "mq-2", state: "merge_queued", merge_queue_position: 2 },
      ],
    });
    expect(boardColumns(cards).doing.map((c) => c.id)).toEqual([
      "running-a",
      "running-b",
      "merging-x",
      "mq-1",
      "mq-2",
      "mq-3",
    ]);
  });

  it("doing 列: 没有 mergeQueuePosition 的 merge_queued 卡排在有号的之后，保持原始相对顺序", () => {
    const cards = toCards({
      cards: [
        { id: "mq-no-pos-a", state: "merge_queued" },
        { id: "running-a", state: "running" },
        { id: "mq-2", state: "merge_queued", merge_queue_position: 2 },
        { id: "mq-no-pos-b", state: "merge_queued" },
        { id: "mq-1", state: "merge_queued", merge_queue_position: 1 },
      ],
    });
    expect(boardColumns(cards).doing.map((c) => c.id)).toEqual([
      "running-a",
      "mq-1",
      "mq-2",
      "mq-no-pos-a",
      "mq-no-pos-b",
    ]);
  });

  it("doing 列排序不影响 queued / needDecision 列的原有顺序", () => {
    const cards = toCards({
      cards: [
        { id: "q-z", state: "queued" },
        { id: "q-a", state: "queued" },
        { id: "n-b", state: "awaiting_merge" },
        { id: "n-a", state: "needs_you" },
        { id: "done-a", state: "done", terminal_at: "2026-11-29T10:00:00Z" },
        { id: "done-b", state: "done", terminal_at: "2026-11-29T11:00:00Z" },
      ],
    });
    const columns = boardColumns(cards);
    expect(columns.queued.map((c) => c.id)).toEqual(["q-z", "q-a"]);
    expect(columns.needDecision.map((c) => c.id)).toEqual(["n-b", "n-a"]);
    expect(columns.done.map((c) => c.id)).toEqual(["done-b", "done-a"]);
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
    const rows: Array<[string, KanbanCard, string]> = [
      ["merging", cardOf({ state: "running", merging: true }), "合并中"],
      ["mergeQueuePosition", cardOf({ state: "merge_queued", mergeQueuePosition: 2 }), "合并队列 #2"],
      ["merge_queued", cardOf({ state: "merge_queued" }), "合并排队中"],
      ["pre_queued", cardOf({ state: "pre_queued", column: "queued" }), "待入队"],
      ["queued", cardOf({ state: "queued", column: "queued" }), "排队中"],
      ["running", cardOf({ state: "running" }), "执行中"],
      ["stale running", cardOf({ state: "running", stale: true }), "执行中 · 已失联"],
      ["needs_you", cardOf({ state: "needs_you", column: "needDecision" }), "需要处理"],
      ["awaiting_merge", cardOf({ state: "awaiting_merge", column: "needDecision" }), "待合并"],
      ["done", cardOf({ state: "done", column: "done" }), "已完成"],
      ["failed", cardOf({ state: "failed", column: "done" }), "失败"],
      ["cancelled", cardOf({ state: "cancelled", column: "done" }), "已取消"],
      ["unknown_future_state", cardOf({ state: "unknown_future_state" }), "进行中"],
      ["stale unknown_future_state", cardOf({ state: "unknown_future_state", stale: true }), "进行中 · 已失联"],
    ];
    for (const [label, card, expected] of rows) {
      expect(cardStatusLabel(card), label).toBe(expected);
    }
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
  it("changing locale changes column titles, status labels, and relative time to non-empty prose", () => {
    setActiveLocale("zh-CN");
    const zh = {
      titles: getColumnTitles(),
      running: cardStatusLabel({
        id: "c", title: "t", state: "running", column: "doing", kind: "implementation",
        stale: false, merging: false, dependsOn: [], dependencyItems: [], blockedBy: [], dependents: [],
      }),
      relative: formatRelativeTime("2026-12-04T11:45:00Z", Date.parse("2026-12-04T12:00:00Z")),
    };
    setActiveLocale("en");
    try {
      const en = {
        titles: getColumnTitles(),
        running: cardStatusLabel({
          id: "c", title: "t", state: "running", column: "doing", kind: "implementation",
          stale: false, merging: false, dependsOn: [], dependencyItems: [], blockedBy: [], dependents: [],
        }),
        relative: formatRelativeTime("2026-12-04T11:45:00Z", Date.parse("2026-12-04T12:00:00Z")),
      };
      for (const value of Object.values(zh.titles)) expect(value).not.toBe("");
      for (const value of Object.values(en.titles)) expect(value).not.toBe("");
      expect(en.titles).not.toEqual(zh.titles);
      expect(en.running).not.toBe("");
      expect(en.relative).not.toBe("");
      expect(en.running).not.toBe(zh.running);
      expect(en.relative).not.toBe(zh.relative);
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
    const rows: Array<{ label: string; blockedBy: KanbanBlockedByEntry[]; expected: ReturnType<typeof cardStatusMeta> }> = [
      { label: "ready", blockedBy: [], expected: { label: "排队中", tone: "neutral", needsAttention: false } },
      {
        label: "waiting only",
        blockedBy: [{ id: "a", title: "A", state: "running", reason: "waiting" }],
        expected: { label: "等待前置", tone: "neutral", needsAttention: false },
      },
      {
        label: "single failed",
        blockedBy: [{ id: "a", title: "A", state: "failed", reason: "failed" }],
        expected: { label: "前置已失败", tone: "danger", needsAttention: true },
      },
      {
        label: "single cancelled",
        blockedBy: [{ id: "a", title: "A", state: "cancelled", reason: "cancelled" }],
        expected: { label: "前置已取消", tone: "danger", needsAttention: true },
      },
      {
        label: "single missing",
        blockedBy: [{ id: "a", title: "A", state: null, reason: "missing" }],
        expected: { label: "前置已删除", tone: "danger", needsAttention: true },
      },
      {
        label: "waiting + failed",
        blockedBy: [
          { id: "a", title: "A", state: "running", reason: "waiting" },
          { id: "b", title: "B", state: "failed", reason: "failed" },
        ],
        expected: { label: "前置异常", tone: "danger", needsAttention: true },
      },
      {
        label: "failed + cancelled",
        blockedBy: [
          { id: "a", title: "A", state: "failed", reason: "failed" },
          { id: "b", title: "B", state: "cancelled", reason: "cancelled" },
        ],
        expected: { label: "前置异常", tone: "danger", needsAttention: true },
      },
      {
        label: "two failed",
        blockedBy: [
          { id: "a", title: "A", state: "failed", reason: "failed" },
          { id: "b", title: "B", state: "failed", reason: "failed" },
        ],
        expected: { label: "前置已失败", tone: "danger", needsAttention: true },
      },
    ];
    for (const row of rows) {
      expect(cardStatusMeta(cardOf({ blockedBy: row.blockedBy })), row.label).toEqual(row.expected);
    }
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
  it("downstream status: real state beats waiting placeholder, derived reason beats card state", () => {
    setActiveLocale("zh-CN");
    const rows: Array<[string, { state: string | null; status: KanbanDependencyStatus }, string]> = [
      ["done terminal", { state: "done", status: "waiting" }, "已完成"],
      ["failed terminal", { state: "failed", status: "waiting" }, "失败"],
      ["cancelled terminal", { state: "cancelled", status: "waiting" }, "已取消"],
      ["running", { state: "running", status: "waiting" }, "执行中"],
      ["unknown falls back", { state: "mystery", status: "waiting" }, "等待前置"],
      ["derived satisfied", { state: "done", status: "satisfied" }, "已完成"],
      ["derived failed", { state: "running", status: "failed" }, "失败"],
      ["derived missing", { state: null, status: "missing" }, "已删除"],
    ];
    for (const [label, input, expected] of rows) {
      expect(dependencyStateLabel(input), label).toBe(expected);
    }
  });
});
