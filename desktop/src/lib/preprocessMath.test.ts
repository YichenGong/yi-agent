import { describe, it, expect } from "vitest";
import { preprocessMath } from "./preprocessMath";

describe("preprocessMath", () => {
  it("converts inline \\(...\\) to $...$", () => {
    expect(preprocessMath("Value is \\(a^2 + b^2 = c^2\\).")).toBe("Value is $a^2 + b^2 = c^2$.");
    expect(preprocessMath("Both \\( x \\) and \\( y \\).")).toBe("Both $x$ and $y$.");
  });

  it("converts block \\[...\\] to multiline $$...$$", () => {
    expect(preprocessMath("Result:\n\\[\\int_0^1 x^2 \\, dx = \\frac{1}{3}\\]\nDone.")).toBe(
      "Result:\n$$\n\\int_0^1 x^2 \\, dx = \\frac{1}{3}\n$$\nDone.",
    );
    expect(preprocessMath("\\[\na + b\n\\]")).toBe("\n$$\na + b\n$$\n");
  });

  it("keeps valid single-dollar inline math intact", () => {
    expect(preprocessMath("Einstein wrote $E = mc^2$.")).toBe("Einstein wrote $E = mc^2$.");
    expect(preprocessMath("$x$, $\\alpha + \\beta$, and $a_1 + a_2$")).toBe(
      "$x$, $\\alpha + \\beta$, and $a_1 + a_2$",
    );
  });

  it("keeps native $$...$$ block math intact without touching inner $", () => {
    const src = "$$\n\\sum_{i=1}^n i = \\frac{n(n+1)}{2}\n$$";
    expect(preprocessMath(src)).toBe(src);
  });

  it("escapes currency amounts and prevents false-positive pairing", () => {
    expect(preprocessMath("价格是 $100")).toBe("价格是 \\$100");
    expect(preprocessMath("It costs $5 and $10.")).toBe("It costs \\$5 and \\$10.");
    expect(preprocessMath("预算 $50 到 $80 之间")).toBe("预算 \\$50 到 \\$80 之间");
    expect(preprocessMath("foo$bar$baz")).toBe("foo\\$bar\\$baz");
    expect(preprocessMath("spaced $ 1 + 2 $ stays text")).toBe(
      "spaced \\$ 1 + 2 \\$ stays text",
    );
  });

  it("does not transform math inside inline code spans", () => {
    expect(preprocessMath("Use `$x$` and `\\(y\\)` and `\\[z\\]`")).toBe(
      "Use `$x$` and `\\(y\\)` and `\\[z\\]`",
    );
    expect(preprocessMath("Double backticks `` `$x$` and \\(a\\) `` end")).toBe(
      "Double backticks `` `$x$` and \\(a\\) `` end",
    );
  });

  it("does not transform math inside fenced code blocks (backticks and tildes)", () => {
    const fencedBacktick = "```tex\n\\(a + b\\)\n\\[c + d\\]\n$100\n```";
    expect(preprocessMath(fencedBacktick)).toBe(fencedBacktick);

    const fencedTilde = "~~~\n\\(x\\)\n$5 and $10\n~~~";
    expect(preprocessMath(fencedTilde)).toBe(fencedTilde);
  });

  it("respects backslash escapes", () => {
    expect(preprocessMath("Escaped \\$100 and \\\\(not math\\\\) and \\\\[not block\\\\]")).toBe(
      "Escaped \\$100 and \\\\(not math\\\\) and \\\\[not block\\\\]",
    );
  });

  it("leaves unclosed delimiters intact for streaming tolerance", () => {
    expect(preprocessMath("Streaming $$\\frac{a}{b")).toBe("Streaming $$\\frac{a}{b");
    expect(preprocessMath("Streaming \\[\\sum_i")).toBe("Streaming \\[\\sum_i");
    expect(preprocessMath("Streaming \\(x + 1")).toBe("Streaming \\(x + 1");
    expect(preprocessMath("Streaming $x + 1")).toBe("Streaming \\$x + 1");
  });

  it("leaves empty \\(\\) and \\[\\] intact", () => {
    expect(preprocessMath("Empty \\(  \\) and \\[   \\]")).toBe("Empty \\(  \\) and \\[   \\]");
  });

  it("does not pair currency $ into a following inline code span", () => {
    expect(preprocessMath("It costs $5; run `a=$b`")).toBe("It costs \\$5; run `a=$b`");
    expect(preprocessMath("It costs $5; run ``a=$b``")).toBe("It costs \\$5; run ``a=$b``");
  });

  it("does not pair currency $ into an adjacent fenced code block", () => {
    const adjacentBacktick = "Cost is $5\n```sh\na=$b\n```";
    expect(preprocessMath(adjacentBacktick)).toBe("Cost is \\$5\n```sh\na=$b\n```");

    const indentedTilde = "Cost is $5\n  ~~~\na=$b\n  ~~~";
    expect(preprocessMath(indentedTilde)).toBe("Cost is \\$5\n  ~~~\na=$b\n  ~~~");
  });

  it("handles escaped backticks and backslash pairs during single-$ lookahead", () => {
    expect(preprocessMath("Cost is $5 \\`not code\\`")).toBe("Cost is \\$5 \\`not code\\`");
    expect(preprocessMath("Cost is $5 \\\\ `a=$b`")).toBe("Cost is \\$5 \\\\ `a=$b`");
  });
});
