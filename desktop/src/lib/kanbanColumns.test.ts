import { describe, expect, it } from "vitest";

import {
  COLUMN_ORDER,
  COLUMN_TITLES,
  boardColumns,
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
