import { describe, expect, it } from "vitest";

import type { PendingAttachment } from "./attachmentLimits";
import { hasDraftContent, type DraftThread } from "./draftThread";
import type { PendingQuote } from "./textQuoteAnchor";

function makeDraft(overrides: Partial<DraftThread> = {}): DraftThread {
  return {
    cwd: "/w",
    mode: "normal",
    modelRef: null,
    reasoningEffort: null,
    text: "",
    links: [],
    ...overrides,
  };
}

describe("hasDraftContent", () => {
  it("returns false for null draft with no attachments or quotes", () => {
    expect(hasDraftContent(null)).toBe(false);
    expect(hasDraftContent(null, [], [])).toBe(false);
  });

  it("returns false for empty or whitespace-only text without links, attachments, or quotes", () => {
    expect(hasDraftContent(makeDraft({ text: "" }))).toBe(false);
    expect(hasDraftContent(makeDraft({ text: "   \n\t  " }))).toBe(false);
  });

  it("returns true when text has non-whitespace characters", () => {
    expect(hasDraftContent(makeDraft({ text: "hello" }))).toBe(true);
    expect(hasDraftContent(makeDraft({ text: "  hi  " }))).toBe(true);
  });

  it("returns true when inline links exist even if text is blank", () => {
    expect(
      hasDraftContent(
        makeDraft({
          text: "",
          links: [{ id: "l1", start: 0, end: 4, label: "@doc", url: "https://example.com" }],
        }),
      ),
    ).toBe(true);
  });

  it("returns true when pending attachments exist even if text is empty", () => {
    const file: PendingAttachment = {
      path: "/tmp/a.pdf",
      name: "a.pdf",
      size: 12,
      kind: "document",
    };
    expect(hasDraftContent(makeDraft(), [file], [])).toBe(true);
  });

  it("returns true when pending quotes exist even if text is empty", () => {
    const quote: PendingQuote = {
      id: "q1",
      itemId: "i1",
      text: "quoted",
      textOffset: 0,
    };
    expect(hasDraftContent(makeDraft(), [], [quote])).toBe(true);
  });
});
