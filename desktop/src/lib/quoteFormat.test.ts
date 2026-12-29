import { describe, it, expect } from "vitest";
import { formatSideQuoteMessage } from "./quoteFormat";

describe("formatSideQuoteMessage", () => {
  it("prefixes each quoted line and appends the question after a blank line", () => {
    expect(formatSideQuoteMessage({ itemId: "a1", text: "line1\nline2" }, "What does this mean?")).toBe(
      "> line1\n> line2\n\nWhat does this mean?",
    );
  });

  it("returns only the quoted block when the question is empty or whitespace", () => {
    expect(formatSideQuoteMessage({ itemId: "a1", text: "line1\nline2" }, "")).toBe("> line1\n> line2");
    expect(formatSideQuoteMessage({ itemId: "a1", text: "line1\nline2" }, "  \n\t ")).toBe(
      "> line1\n> line2",
    );
  });

  it("trims surrounding whitespace on a non-empty question", () => {
    expect(formatSideQuoteMessage({ itemId: "a1", text: "line1\nline2" }, "  Why?  ")).toBe(
      "> line1\n> line2\n\nWhy?",
    );
  });
});
