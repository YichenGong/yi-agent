import { describe, expect, it } from "vitest";
import { nextMarqueeIndex, safeMarqueeIndex } from "./marquee";

describe("nextMarqueeIndex", () => {
  it("advances within the list", () => {
    expect(nextMarqueeIndex(0, 3)).toBe(1);
    expect(nextMarqueeIndex(1, 3)).toBe(2);
  });

  it("wraps back to zero at the end", () => {
    expect(nextMarqueeIndex(2, 3)).toBe(0);
  });

  it("stays at zero for an empty or single-item list", () => {
    expect(nextMarqueeIndex(0, 0)).toBe(0);
    expect(nextMarqueeIndex(5, 0)).toBe(0);
    expect(nextMarqueeIndex(0, 1)).toBe(0);
  });

  it("recovers from an out-of-range index", () => {
    // 列表从 5 条缩到 3 条后，旧索引 4 必须能回到合法范围。
    expect(nextMarqueeIndex(4, 3)).toBe(0);
    expect(nextMarqueeIndex(99, 2)).toBe(0);
  });

  it("starts from the head when the index went negative", () => {
    expect(nextMarqueeIndex(-1, 3)).toBe(0);
  });
});

describe("safeMarqueeIndex", () => {
  it("passes a usable index through", () => {
    expect(safeMarqueeIndex(0, 3)).toBe(0);
    expect(safeMarqueeIndex(2, 3)).toBe(2);
  });

  it("falls back to zero for an empty list", () => {
    expect(safeMarqueeIndex(0, 0)).toBe(0);
    expect(safeMarqueeIndex(7, 0)).toBe(0);
  });

  it("falls back to zero when the list shrank under the index", () => {
    // 定时器还没跑，列表已经从 5 条缩到 3 条：旧索引 4 会取到 undefined。
    expect(safeMarqueeIndex(4, 3)).toBe(0);
    expect(safeMarqueeIndex(-1, 3)).toBe(0);
  });
});
