import { describe, it, expect } from "vitest";
import {
  applyLinkToSelection,
  deleteBackwardAtomic,
  deleteForwardAtomic,
  DraftUndoStack,
  draftLinksToWire,
  normalizeHttpUrl,
  normalizeSelectionForLinks,
  reconcileLinksAfterTextChange,
  stepCursorLeft,
  stepCursorRight,
  unlinkToken,
  updateLinkUrl,
  utf16ToUtf8Offset,
  utf8ToUtf16Offset,
  wireLinksToUtf16,
  type DraftInlineLink,
  type DraftSnapshot,
} from "./inlineLinks";

describe("utf16 <-> utf8 offsets", () => {
  it("round-trips across ASCII, Chinese, and emoji", () => {
    const text = "a😀中b";
    const utf16Offsets = [0, 1, 3, 4, 5];
    const utf8Offsets = [0, 1, 5, 8, 9];
    utf16Offsets.forEach((o, i) => {
      expect(utf16ToUtf8Offset(text, o)).toBe(utf8Offsets[i]);
      expect(utf8ToUtf16Offset(text, utf8Offsets[i])).toBe(o);
    });
    for (const o of utf16Offsets) {
      expect(utf8ToUtf16Offset(text, utf16ToUtf8Offset(text, o))).toBe(o);
    }
    for (const o of utf8Offsets) {
      expect(utf16ToUtf8Offset(text, utf8ToUtf16Offset(text, o))).toBe(o);
    }
  });

  it("maps pure ASCII offsets one-to-one", () => {
    expect(utf16ToUtf8Offset("hello world", 5)).toBe(5);
    expect(utf8ToUtf16Offset("hello world", 5)).toBe(5);
  });
});

describe("normalizeHttpUrl", () => {
  it("accepts http and https URLs", () => {
    expect(normalizeHttpUrl("https://a.com/b")).toBe("https://a.com/b");
    expect(normalizeHttpUrl("http://localhost:3000")).toBe("http://localhost:3000");
  });

  it("adds https for bare hosts only when implicit https is allowed", () => {
    expect(normalizeHttpUrl("example.com/doc")).toBeNull();
    expect(normalizeHttpUrl("example.com/doc", true)).toBe("https://example.com/doc");
    expect(normalizeHttpUrl("localhost:3000", true)).toBe("https://localhost:3000");
  });

  it("rejects dangerous schemes and strings with whitespace", () => {
    for (const bad of [
      "javascript:alert(1)",
      "data:text/html,x",
      "file:///etc/passwd",
      "https://a.com/ b",
      "   ",
    ]) {
      expect(normalizeHttpUrl(bad)).toBeNull();
      expect(normalizeHttpUrl(bad, true)).toBeNull();
    }
  });
});

describe("applyLinkToSelection", () => {
  const text = "请看 接口文档 吧";
  const start = text.indexOf("接口文档");
  const end = start + "接口文档".length;

  it("turns the selected text into an @token and points the range at it", () => {
    const res = applyLinkToSelection(text, [], start, end, "https://example.com/api");
    expect(res).not.toBeNull();
    expect(res!.text).toBe("请看 @接口文档 吧");
    expect(res!.links).toHaveLength(1);
    const link = res!.links[0];
    expect(link.label).toBe("接口文档");
    expect(link.url).toBe("https://example.com/api");
    expect(res!.text.slice(link.start, link.end)).toBe("@接口文档");
    expect(link.start).toBe(res!.text.indexOf("@接口文档"));
    expect(res!.caret).toBe(link.end);
  });

  it("keeps leading and trailing whitespace outside the token", () => {
    const src = "a  接口文档  b";
    const s = src.indexOf(" 接口文档 ");
    const res = applyLinkToSelection(
      src,
      [],
      s,
      s + " 接口文档 ".length,
      "https://example.com/x",
    );
    expect(res).not.toBeNull();
    expect(res!.text).toBe("a  @接口文档  b");
    const l = res!.links[0];
    expect(res!.text.slice(l.start, l.end)).toBe("@接口文档");
  });

  it("does not double the @ when the selection already starts with one", () => {
    const src = "看 @接口文档 吧";
    const s = src.indexOf("@接口文档");
    const res = applyLinkToSelection(
      src,
      [],
      s,
      s + "@接口文档".length,
      "https://example.com/api",
    );
    expect(res).not.toBeNull();
    expect(res!.text).toBe("看 @接口文档 吧");
    expect(res!.links[0].label).toBe("接口文档");
    expect(res!.links[0].start).toBe(s);
    expect(res!.links[0].end).toBe(s + "@接口文档".length);
  });

  it("rejects blank selections, multiline selections, and invalid URLs", () => {
    expect(applyLinkToSelection("abc\n def", [], 0, 5, "https://example.com")).toBeNull();
    expect(applyLinkToSelection("a   b", [], 1, 4, "https://example.com")).toBeNull();
    expect(applyLinkToSelection("abc def", [], 0, 3, "javascript:alert(1)")).toBeNull();
  });

  it("keeps two same-named tokens with different URLs independently", () => {
    const src = "文档 和 文档";
    const first = applyLinkToSelection(src, [], 0, 2, "https://a.example/doc")!;
    expect(first.text).toBe("@文档 和 文档");
    const secondStart = first.text.indexOf("文档", 3);
    const second = applyLinkToSelection(
      first.text,
      first.links,
      secondStart,
      secondStart + 2,
      "https://b.example/doc",
    )!;
    expect(second.text).toBe("@文档 和 @文档");
    expect(second.links).toHaveLength(2);
    expect(second.links.map((l) => l.url)).toEqual([
      "https://a.example/doc",
      "https://b.example/doc",
    ]);
    for (const l of second.links) {
      expect(second.text.slice(l.start, l.end)).toBe("@" + l.label);
      expect(l.label).toBe("文档");
    }
    expect(second.links[0].id).not.toBe(second.links[1].id);
  });
});

describe("updateLinkUrl", () => {
  const links: DraftInlineLink[] = [
    { id: "l1", start: 3, end: 8, label: "接口文档", url: "https://a.example" },
    { id: "l2", start: 10, end: 13, label: "文档", url: "https://b.example" },
  ];

  it("replaces the URL of the matching link and supports implicit https", () => {
    const out = updateLinkUrl(links, "l1", "example.com/new");
    expect(out).not.toBeNull();
    expect(out![0].url).toBe("https://example.com/new");
    expect(out![1]).toEqual(links[1]);
  });

  it("returns null for an unknown id or an invalid URL", () => {
    expect(updateLinkUrl(links, "nope", "https://c.example")).toBeNull();
    expect(updateLinkUrl(links, "l1", "javascript:alert(1)")).toBeNull();
  });
});

describe("unlinkToken", () => {
  it("removes the binding and the leading @, shifting later tokens", () => {
    let res = applyLinkToSelection("请看 接口文档 吧", [], 3, 7, "https://example.com/api")!;
    const first = res.links[0];
    const secondStart = res.text.length;
    res = applyLinkToSelection(
      res.text + " 文档",
      res.links,
      secondStart + 1,
      secondStart + 3,
      "https://example.com/b",
    )!;
    expect(res.links).toHaveLength(2);
    const later = res.links[1];
    const unlinked = unlinkToken(res.text, res.links, first.id)!;
    expect(unlinked).not.toBeNull();
    expect(unlinked.text).toBe("请看 接口文档 吧 @文档");
    expect(unlinked.links).toHaveLength(1);
    expect(unlinked.links[0].start).toBe(later.start - 1);
    expect(unlinked.links[0].end).toBe(later.end - 1);
    expect(unlinked.caret).toBe(first.start);
  });

  it("returns null for an unknown id", () => {
    expect(
      unlinkToken("请看 @接口文档", [
        { id: "l1", start: 3, end: 8, label: "接口文档", url: "https://a.example" },
      ], "missing"),
    ).toBeNull();
  });
});

describe("cursor stepping and selection normalization", () => {
  const link: DraftInlineLink = {
    id: "l1",
    start: 3,
    end: 8,
    label: "接口文档",
    url: "https://e.com",
  };

  it("stepCursorLeft jumps over the token from inside or its end", () => {
    expect(stepCursorLeft(8, [link])).toBe(3);
    expect(stepCursorLeft(5, [link])).toBe(3);
    expect(stepCursorLeft(3, [link])).toBe(2);
    expect(stepCursorLeft(0, [link])).toBe(0);
  });

  it("stepCursorRight jumps over the token from inside or its start", () => {
    expect(stepCursorRight(3, [link])).toBe(8);
    expect(stepCursorRight(5, [link])).toBe(8);
    expect(stepCursorRight(8, [link])).toBe(9);
  });

  it("normalizeSelectionForLinks expands partial overlaps to whole tokens", () => {
    expect(normalizeSelectionForLinks(4, 6, [link])).toEqual({ start: 3, end: 8 });
    expect(normalizeSelectionForLinks(0, 5, [link])).toEqual({ start: 0, end: 8 });
    expect(normalizeSelectionForLinks(0, 2, [link])).toEqual({ start: 0, end: 2 });
    expect(normalizeSelectionForLinks(3, 3, [link])).toEqual({ start: 3, end: 3 });
    expect(normalizeSelectionForLinks(7, 2, [link])).toEqual({ start: 2, end: 8 });
  });
});

describe("atomic deletion", () => {
  const mk = (): { text: string; links: DraftInlineLink[] } => ({
    text: "请看 @接口文档 吧 @文档",
    links: [
      { id: "l1", start: 3, end: 8, label: "接口文档", url: "https://a.example" },
      { id: "l2", start: 11, end: 14, label: "文档", url: "https://b.example" },
    ],
  });

  it("deleteBackwardAtomic removes the token right before the caret", () => {
    const { text, links } = mk();
    const res = deleteBackwardAtomic(text, links, 8, 8)!;
    expect(res).not.toBeNull();
    expect(res.text).toBe("请看  吧 @文档");
    expect(res.caret).toBe(3);
    expect(res.links).toHaveLength(1);
    expect(res.links[0].start).toBe(6);
    expect(res.links[0].end).toBe(9);
    expect(res.text.slice(res.links[0].start, res.links[0].end)).toBe("@文档");
  });

  it("deleteBackwardAtomic falls through away from a boundary", () => {
    const { text, links } = mk();
    expect(deleteBackwardAtomic(text, links, 2, 2)).toBeNull();
    expect(deleteBackwardAtomic(text, links, 1, 2)).toBeNull();
  });

  it("deleteForwardAtomic removes the token right after the caret", () => {
    const { text, links } = mk();
    const res = deleteForwardAtomic(text, links, 3, 3)!;
    expect(res).not.toBeNull();
    expect(res.text).toBe("请看  吧 @文档");
    expect(res.caret).toBe(3);
    expect(res.links).toHaveLength(1);
    expect(res.links[0].start).toBe(6);
    expect(res.links[0].end).toBe(9);
  });

  it("deleteForwardAtomic falls through away from a boundary", () => {
    const { text, links } = mk();
    expect(deleteForwardAtomic(text, links, 4, 4)).toBeNull();
  });
});

describe("reconcileLinksAfterTextChange", () => {
  const links: DraftInlineLink[] = [
    { id: "l1", start: 3, end: 8, label: "接口文档", url: "https://a.example" },
  ];
  const text = "请看 @接口文档 吧";

  it("shifts links after text inserted before them", () => {
    const next = "前言 请看 @接口文档 吧";
    const out = reconcileLinksAfterTextChange(text, next, links);
    expect(out).toHaveLength(1);
    expect(next.slice(out[0].start, out[0].end)).toBe("@接口文档");
    expect(out[0].start).toBe(6);
  });

  it("shifts links left after text deleted before them", () => {
    const next = "请 @接口文档 吧";
    const out = reconcileLinksAfterTextChange(text, next, links);
    expect(out).toHaveLength(1);
    expect(next.slice(out[0].start, out[0].end)).toBe("@接口文档");
    expect(out[0].start).toBe(2);
  });

  it("leaves links untouched when editing to their right", () => {
    const next = "请看 @接口文档 吧!!";
    const out = reconcileLinksAfterTextChange(text, next, links);
    expect(out).toHaveLength(1);
    expect(out[0]).toEqual(links[0]);
  });

  it("drops a link broken from the inside without disturbing others", () => {
    const two: DraftInlineLink[] = [
      ...links,
      { id: "l2", start: 11, end: 14, label: "文档", url: "https://b.example" },
    ];
    const src = "请看 @接口文档 吧 @文档";
    const next = "请看 @接口文X 吧 @文档";
    const out = reconcileLinksAfterTextChange(src, next, two);
    expect(out).toHaveLength(1);
    expect(out[0].id).toBe("l2");
    expect(next.slice(out[0].start, out[0].end)).toBe("@文档");
  });
});

describe("draftLinksToWire / wireLinksToUtf16", () => {
  it("converts draft links to UTF-8 byte offsets and back", () => {
    const text = "😀 请看 @接口文档";
    const link: DraftInlineLink = {
      id: "l1",
      start: text.indexOf("@"),
      end: text.length,
      label: "接口文档",
      url: "https://e.com",
    };
    const wire = draftLinksToWire(text, [link]);
    expect(wire).toEqual([
      {
        start: utf16ToUtf8Offset(text, link.start),
        end: utf16ToUtf8Offset(text, link.end),
        url: "https://e.com",
      },
    ]);
    expect(wireLinksToUtf16(text, wire)).toEqual([
      { start: link.start, end: link.end, url: "https://e.com" },
    ]);
  });

  it("filters out-of-range and overlapping wire links safely", () => {
    const text = "请看 @接口文档 @文档";
    const out = wireLinksToUtf16(text, [
      { start: 0, end: 999, url: "https://oob.example" },
      { start: utf16ToUtf8Offset(text, 3), end: utf16ToUtf8Offset(text, 8), url: "https://a.example" },
      { start: utf16ToUtf8Offset(text, 6), end: utf16ToUtf8Offset(text, 10), url: "https://overlap.example" },
      { start: utf16ToUtf8Offset(text, 9), end: utf16ToUtf8Offset(text, 12), url: "https://b.example" },
    ]);
    expect(out).toHaveLength(2);
    expect(out.map((l) => l.url)).toEqual(["https://a.example", "https://b.example"]);
  });

  it("drops wire links whose URL scheme is not http(s)", () => {
    const text = "看 @接口文档 和 @设计稿 和 @数据";
    const tok = (needle: string) => {
      const start = text.indexOf(needle);
      return { start: utf16ToUtf8Offset(text, start), end: utf16ToUtf8Offset(text, start + needle.length) };
    };
    const out = wireLinksToUtf16(text, [
      { ...tok("@接口文档"), url: "javascript:alert(1)" },
      { ...tok("@设计稿"), url: "https://ok.example/design" },
      { ...tok("@数据"), url: "data:text/html,x" },
    ]);
    expect(out).toHaveLength(1);
    expect(out[0].url).toBe("https://ok.example/design");
  });
});

describe("DraftUndoStack", () => {
  const snap = (text: string, links: DraftInlineLink[] = []): DraftSnapshot => ({
    text,
    links,
    selectionStart: text.length,
    selectionEnd: text.length,
  });

  it("restores text and links through push -> undo -> redo", () => {
    const stack = new DraftUndoStack();
    const a = snap("请看 @接口文档");
    const b = snap("请看 @接口文档 吧", [
      { id: "l1", start: 3, end: 8, label: "接口文档", url: "https://e.com" },
    ]);
    stack.push(a);
    expect(stack.undo(b)).toEqual(a);
    expect(stack.redo(a)).toEqual({ ...b });
  });

  it("drops the oldest snapshot beyond 64 steps", () => {
    const stack = new DraftUndoStack();
    for (let i = 0; i <= 64; i++) stack.push(snap(`s${i}`));
    let cur = snap("current");
    const seen: string[] = [];
    for (let i = 0; i < 64; i++) {
      const prev = stack.undo(cur);
      expect(prev).not.toBeNull();
      cur = prev!;
      seen.push(cur.text);
    }
    expect(seen[0]).toBe("s64");
    expect(seen[63]).toBe("s1");
    expect(seen).not.toContain("s0");
    expect(stack.undo(cur)).toBeNull();
  });
});
