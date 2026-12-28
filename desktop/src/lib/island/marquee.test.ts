import { describe, expect, it } from "vitest";
import { marqueeRows, nextMarqueeIndex, safeMarqueeIndex } from "./marquee";

describe("nextMarqueeIndex", () => {
  it("advances and wraps within the list", () => {
    const cases: Array<[string, number, number, number]> = [
      ["advances within the list (0->1)", 0, 3, 1],
      ["advances within the list (1->2)", 1, 3, 2],
      ["wraps back to zero at the end", 2, 3, 0],
      ["stays at zero for an empty list (0)", 0, 0, 0],
      ["stays at zero for an empty list (5)", 5, 0, 0],
      ["stays at zero for a single-item list", 0, 1, 0],
      // 列表从 5 条缩到 3 条后，旧索引 4 必须能回到合法范围。
      ["recovers from an out-of-range index (4 of 3)", 4, 3, 0],
      ["recovers from an out-of-range index (99 of 2)", 99, 2, 0],
      ["starts from the head when the index went negative", -1, 3, 0],
    ];
    for (const [label, index, length, expected] of cases) {
      expect(nextMarqueeIndex(index, length), label).toBe(expected);
    }
  });
});

describe("safeMarqueeIndex", () => {
  it("passes usable indices through and falls back to zero otherwise", () => {
    const cases: Array<[string, number, number, number]> = [
      ["passes a usable index through (0 of 3)", 0, 3, 0],
      ["passes a usable index through (2 of 3)", 2, 3, 2],
      ["falls back to zero for an empty list (0)", 0, 0, 0],
      ["falls back to zero for an empty list (7)", 7, 0, 0],
      // 定时器还没跑，列表已经从 5 条缩到 3 条：旧索引 4 会取到 undefined。
      ["falls back to zero when the list shrank under the index (4 of 3)", 4, 3, 0],
      ["falls back to zero when the list shrank under the index (-1 of 3)", -1, 3, 0],
    ];
    for (const [label, index, length, expected] of cases) {
      expect(safeMarqueeIndex(index, length), label).toBe(expected);
    }
  });
});

describe("marqueeRows", () => {
  it("renders the current row and appends the next only while moving", () => {
    // 静止时 DOM 里只能有一个标题：否则辅助技术读到重复内容，文本查询也会
    // 命中两处（实测踩过）。
    // 末尾时下一行必须是第一条，才能无缝回绕（spec §4.1）。
    // 长度 1 不翻页：即使传入 moving 也不该渲染出一行重复的标题。
    const cases: Array<[string, string[], number, boolean, string[]]> = [
      ["renders only the current row when idle", ["a", "b", "c"], 0, false, ["a"]],
      ["appends the next row only while moving", ["a", "b", "c"], 0, true, ["a", "b"]],
      ["wraps the next row to the head at the last index", ["a", "b", "c"], 2, true, ["c", "a"]],
      ["is empty for an empty list", [], 0, true, []],
      ["keeps a single item single even while moving", ["only"], 0, true, ["only"]],
    ];
    for (const [label, rows, index, moving, expected] of cases) {
      expect(marqueeRows(rows, index, moving), label).toEqual(expected);
    }
  });
});
