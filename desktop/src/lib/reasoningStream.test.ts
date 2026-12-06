import { describe, expect, it } from "vitest";
import {
  MAX_LINE_UNITS,
  computeRevealStep,
  sliceHighlightTail,
  visualUnits,
  wrapReasoningLines,
} from "./reasoningStream";

describe("visualUnits", () => {
  it("counts ASCII as 1 and CJK/wide chars as 2", () => {
    expect(visualUnits("a")).toBe(1);
    expect(visualUnits(" ")).toBe(1);
    expect(visualUnits("思")).toBe(2);
    expect(visualUnits("。")).toBe(2);
  });
});

describe("wrapReasoningLines", () => {
  it("returns empty array for empty or whitespace-only text", () => {
    expect(wrapReasoningLines("")).toEqual([]);
    expect(wrapReasoningLines("   \n\t\r\n  ")).toEqual([]);
  });

  it("splits on explicit newlines, normalizes horizontal spaces, and skips blank paragraphs", () => {
    const lines = wrapReasoningLines("第一段   逻辑\n\n第二段\t检查");
    expect(lines.map((l) => l.text)).toEqual(["第一段 逻辑", "第二段 检查"]);
  });

  it("does NOT break early on sentence punctuation before reaching maxUnits", () => {
    const text = "第一步。第二步。第三步！";
    const lines = wrapReasoningLines(text, MAX_LINE_UNITS);
    expect(lines).toHaveLength(1);
    expect(lines[0].text).toBe(text);
  });

  it("wraps long CJK paragraphs cleanly at maxUnits", () => {
    // 40 CJK chars = 80 units -> with maxUnits=64, 32 chars on line 1, 8 on line 2
    const text = "思".repeat(40);
    const lines = wrapReasoningLines(text, 64);
    expect(lines).toHaveLength(2);
    expect(Array.from(lines[0].text)).toHaveLength(32);
    expect(Array.from(lines[1].text)).toHaveLength(8);
  });

  it("prefers breaking at nearby English word spaces without splitting words", () => {
    const text = "checking the reasoning stream implementation details carefully now";
    const lines = wrapReasoningLines(text, 30);
    expect(lines.length).toBeGreaterThanOrEqual(2);
    for (const line of lines) {
      expect(line.text.startsWith(" ")).toBe(false);
      expect(line.text.endsWith(" ")).toBe(false);
    }
    expect(lines[0].text).toBe("checking the reasoning stream");
  });

  it("preserves prefix stability as characters are appended one by one", () => {
    const full =
      "正在检查 session.ts 里的事件路由逻辑，准备确认三行预览窗在满行上推时不会改动前面已经折好的行内容。";
    const chars = Array.from(full);
    let prevLines = wrapReasoningLines("", 32);
    for (let i = 1; i <= chars.length; i += 1) {
      const nextLines = wrapReasoningLines(chars.slice(0, i).join(""), 32);
      // Every completed line (all except possibly the last) must stay unchanged
      for (let row = 0; row < prevLines.length - 1; row += 1) {
        expect(nextLines[row].text).toBe(prevLines[row].text);
        expect(nextLines[row].startChar).toBe(prevLines[row].startChar);
      }
      prevLines = nextLines;
    }
  });

  it("tracks monotonically increasing startChar/endChar codepoint indices", () => {
    const lines = wrapReasoningLines("第一行内容。\n第二行内容。", 64);
    expect(lines).toHaveLength(2);
    expect(lines[0].startChar).toBe(0);
    expect(lines[0].endChar).toBe(Array.from(lines[0].text).length);
    expect(lines[1].startChar).toBe(lines[0].endChar);
    expect(lines[1].endChar).toBe(
      lines[0].endChar + Array.from(lines[1].text).length,
    );
  });
});

describe("computeRevealStep", () => {
  it("returns 0 when backlog <= 0", () => {
    expect(computeRevealStep(0, false)).toBe(0);
    expect(computeRevealStep(-3, false)).toBe(0);
    expect(computeRevealStep(0, true)).toBe(0);
  });

  it("reveals 1 char/frame for small backlog and scales smoothly up to 8", () => {
    expect(computeRevealStep(1, false)).toBe(1);
    expect(computeRevealStep(6, false)).toBe(1);
    expect(computeRevealStep(7, false)).toBe(2);
    expect(computeRevealStep(12, false)).toBe(2);
    expect(computeRevealStep(24, false)).toBe(4);
    expect(computeRevealStep(60, false)).toBe(8);
    expect(computeRevealStep(240, false)).toBe(8);
  });

  it("jumps forward when backlog exceeds 240 leaving 40 chars to animate", () => {
    expect(computeRevealStep(300, false)).toBe(260);
  });

  it("flushes <= 40 remaining chars rapidly and snaps > 40 immediately", () => {
    expect(computeRevealStep(10, true)).toBe(4);
    expect(computeRevealStep(40, true)).toBe(10);
    expect(computeRevealStep(41, true)).toBe(41);
    expect(computeRevealStep(2, true)).toBe(2);
  });
});

describe("sliceHighlightTail", () => {
  it("splits a long line into base, warm (3), bright, and fresh chars with global keys", () => {
    const line = { text: "abcdefghij", startChar: 100, endChar: 110 };
    // Last 2 chars ("ij", global 108..110) are fresh
    const slices = sliceHighlightTail(line, 108);
    expect(slices.base).toBe("abcd");
    expect(slices.warm).toBe("efg");
    expect(slices.bright).toBe("h");
    expect(slices.fresh).toEqual([
      { ch: "i", key: 108 },
      { ch: "j", key: 109 },
    ]);
  });

  it("handles short lines and fresh counts exceeding 3 without overlapping slices", () => {
    const line = { text: "你好世界", startChar: 0, endChar: 4 };
    const slices = sliceHighlightTail(line, 0);
    expect(slices.base).toBe("");
    expect(slices.warm).toBe("");
    expect(slices.bright).toBe("");
    expect(slices.fresh.map((f) => f.ch).join("")).toBe("你好世界");
  });

  it("produces no fresh chars when freshFromGlobalChar >= endChar", () => {
    const line = { text: "abcdefgh", startChar: 10, endChar: 18 };
    const slices = sliceHighlightTail(line, 18);
    expect(slices.base).toBe("ab");
    expect(slices.warm).toBe("cde");
    expect(slices.bright).toBe("fgh");
    expect(slices.fresh).toEqual([]);
  });
});
