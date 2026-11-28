import { describe, expect, it } from "vitest";

import {
  COLUMN_ORDER,
  COLUMN_TITLES,
  boardColumns,
  parseMergeBlock,
  toCards,
} from "./kanbanColumns";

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
