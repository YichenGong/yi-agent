import { describe, expect, it } from "vitest";
import {
  pickNextMarqueeCursor,
  splitReasoningLines,
  visualUnits,
} from "./reasoningMarquee";

describe("visualUnits", () => {
  it("counts ASCII printable chars as 1 and CJK chars as 2", () => {
    expect(visualUnits("a")).toBe(1);
    expect(visualUnits(" ")).toBe(1);
    expect(visualUnits("思")).toBe(2);
    expect(visualUnits("。")).toBe(2);
  });
});

describe("splitReasoningLines", () => {
  it("returns empty array for empty or whitespace-only text", () => {
    expect(splitReasoningLines("")).toEqual([]);
    expect(splitReasoningLines("   \n\t\r\n  ")).toEqual([]);
  });

  it("splits on newlines, normalizes horizontal spaces, and skips blank lines", () => {
    expect(splitReasoningLines("第一行\r\n\r\n  第二行   测试  \n第三行")).toEqual([
      "第一行",
      "第二行 测试",
      "第三行",
    ]);
  });

  it("splits after sentence punctuation once minimum visual width is reached", () => {
    const text = "正在检查路由逻辑。接下来核对状态机的边界条件！最后跑测试。";
    expect(splitReasoningLines(text)).toEqual([
      "正在检查路由逻辑。",
      "接下来核对状态机的边界条件！",
      "最后跑测试。",
    ]);
  });

  it("does not split on punctuation when the segment is shorter than 10 visual units", () => {
    // "好。" is 4 visual units (< 10), so it stays attached to the following text.
    const text = "好。继续检查接下来的实现细节。完成";
    expect(splitReasoningLines(text)).toEqual([
      "好。继续检查接下来的实现细节。",
      "完成",
    ]);
  });

  it("soft-splits long English text at word boundary near 44 visual units", () => {
    const text = "checking the session event router carefully before updating the component state";
    const lines = splitReasoningLines(text);
    expect(lines.length).toBeGreaterThanOrEqual(2);
    // Should break on spaces rather than slicing a word in half.
    expect(lines[0]).not.toMatch(/\S-$/);
    expect(lines.join(" ")).toBe(text);
  });

  it("hard-splits long CJK text without punctuation around 44 visual units (22 chars)", () => {
    const text = "这是一段没有任何标点符号的连续中文思考过程用来验证定长切分是否生效";
    const lines = splitReasoningLines(text);
    expect(lines).toEqual([
      "这是一段没有任何标点符号的连续中文思考过程用",
      "来验证定长切分是否生效",
    ]);
  });

  it("keeps earlier lines prefix-stable as new deltas append to the tail", () => {
    const step1 = splitReasoningLines("先读代码结构。正在看");
    const step2 = splitReasoningLines("先读代码结构。正在看 ChatView 组件实现。");
    expect(step1[0]).toBe("先读代码结构。");
    expect(step2[0]).toBe("先读代码结构。");
    expect(step2[1]).toBe("正在看 ChatView 组件实现。");
  });
});

describe("pickNextMarqueeCursor", () => {
  it("stays put when already on the latest line or when list is empty", () => {
    expect(pickNextMarqueeCursor(0, 0)).toBe(0);
    expect(pickNextMarqueeCursor(0, 1)).toBe(0);
    expect(pickNextMarqueeCursor(3, 4)).toBe(3);
  });

  it("advances one line at a time when lag is at most 3", () => {
    expect(pickNextMarqueeCursor(0, 2)).toBe(1); // lag 1
    expect(pickNextMarqueeCursor(0, 3)).toBe(1); // lag 2
    expect(pickNextMarqueeCursor(0, 4)).toBe(1); // lag 3
  });

  it("skips stale intermediate lines when lag exceeds 3, keeping the last 3 lines", () => {
    // lineCount = 10 -> last = 9, lag = 9 > 3 -> jumps to last - 2 = 7
    expect(pickNextMarqueeCursor(0, 10)).toBe(7);
    expect(pickNextMarqueeCursor(7, 10)).toBe(8);
    expect(pickNextMarqueeCursor(8, 10)).toBe(9);
  });
});

describe("splitReasoningLines ASCII punctuation word-edge guard", () => {
  // spec §3.1 说「遇到句末标点就切」。ASCII 的 `.`/`!`/`?`/`;` 还大量出现在
  // 标识符、小数、缩写里（`session.ts`、`1.5`、`e.g.`），无条件断开会把它们腰斩。
  // 新规则：ASCII 句读标点只有在其后是串尾、空白或另一个句读标点时才切分。
  // 下面四例都已满 10 视觉宽度，保证真的走到句读切点、不是被长度提前截断。

  it("does not split inside a filename or identifier containing a dot", () => {
    expect(splitReasoningLines("正在检查 session.ts 里的事件路由逻辑。")).toEqual([
      "正在检查 session.ts 里的事件路由逻辑。",
    ]);
  });

  it("does not split a decimal number at the dot", () => {
    expect(splitReasoningLines("the timeout is 1.5 seconds")).toEqual([
      "the timeout is 1.5 seconds",
    ]);
  });

  it("does not split an abbreviation at its inner dots", () => {
    expect(splitReasoningLines("我们需要格外注意 e.g. 这种写法")).toEqual([
      "我们需要格外注意 e.g.",
      "这种写法",
    ]);
  });

  it("still splits a real ASCII sentence end followed by whitespace", () => {
    expect(splitReasoningLines("First sentence. Second sentence here.")).toEqual([
      "First sentence.",
      "Second sentence here.",
    ]);
  });
});
