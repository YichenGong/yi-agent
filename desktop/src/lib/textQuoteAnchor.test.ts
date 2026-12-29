/** @vitest-environment jsdom */
import { afterEach, describe, it, expect } from "vitest";
import {
  captureSelectionQuote,
  resolveQuoteRange,
  computeRelativeRects,
} from "./textQuoteAnchor";

function select(startNode: Node, startOffset: number, endNode: Node, endOffset: number): Selection {
  const sel = window.getSelection();
  if (!sel) throw new Error("jsdom selection unavailable");
  sel.setBaseAndExtent(startNode, startOffset, endNode, endOffset);
  return sel;
}

function mount(html: string): HTMLElement {
  const root = document.createElement("div");
  root.innerHTML = html;
  document.body.appendChild(root);
  return root;
}

afterEach(() => {
  window.getSelection()?.removeAllRanges();
  document.body.innerHTML = "";
});

describe("captureSelectionQuote", () => {
  it("captures a selection spanning inline elements with exact item, text, offset, prefix and suffix", () => {
    const root = mount(
      `<div data-item-id="a1"><div data-quotable="true"><p>Before text here: Hello <strong>bold</strong> <code>code</code> world and after text.</p></div></div>`,
    );
    const p = root.querySelector("p")!;
    const startText = p.firstChild as Text;
    const endText = p.lastChild as Text;

    // "Hello " starts at flat offset 18; " world and after text." ends selection after " world" (offset 6).
    const sel = select(startText, 18, endText, 6);
    const captured = captureSelectionQuote(sel, root);

    expect(captured).not.toBeNull();
    expect(captured!.itemId).toBe("a1");
    expect(captured!.text).toBe("Hello bold code world");
    expect(captured!.textOffset).toBe(18);
    expect(captured!.prefix).toBe("Before text here: ");
    expect(captured!.suffix).toBe(" and after text.");
    expect(captured!.range.toString()).toBe("Hello bold code world");
  });

  it("normalizes reversed selections to the same quote", () => {
    const root = mount(
      `<div data-item-id="a1"><div data-quotable="true"><p>Before text here: Hello <strong>bold</strong> <code>code</code> world and after text.</p></div></div>`,
    );
    const p = root.querySelector("p")!;
    const startText = p.firstChild as Text;
    const endText = p.lastChild as Text;

    // Base (anchor) after focus.
    const sel = select(endText, 6, startText, 18);
    const captured = captureSelectionQuote(sel, root);

    expect(captured).not.toBeNull();
    expect(captured!.text).toBe("Hello bold code world");
    expect(captured!.textOffset).toBe(18);
    expect(captured!.prefix).toBe("Before text here: ");
    expect(captured!.suffix).toBe(" and after text.");
    expect(captured!.range.toString()).toBe("Hello bold code world");
  });

  it("limits prefix and suffix to 24 characters and omits empty context", () => {
    const longPrefix = "0123456789012345678901234567890";
    const longSuffix = "abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOP";
    const root = mount(
      `<div data-item-id="a1"><div data-quotable="true"><p>${longPrefix}TARGET${longSuffix}</p></div></div>`,
    );
    const textNode = root.querySelector("p")!.firstChild as Text;
    const start = longPrefix.length;
    const end = start + "TARGET".length;

    const captured = captureSelectionQuote(select(textNode, start, textNode, end), root);
    expect(captured).not.toBeNull();
    expect(captured!.text).toBe("TARGET");
    expect(captured!.textOffset).toBe(start);
    expect(captured!.prefix).toBe(longPrefix.slice(-24));
    expect(captured!.suffix).toBe(longSuffix.slice(0, 24));

    // Selection touching both edges has no prefix or suffix.
    const whole = captureSelectionQuote(select(textNode, 0, textNode, textNode.data.length), root);
    expect(whole).not.toBeNull();
    expect(whole!.prefix).toBeUndefined();
    expect(whole!.suffix).toBeUndefined();
  });

  it("rejects collapsed selections", () => {
    const root = mount(
      `<div data-item-id="a1"><div data-quotable="true"><p>Hello world</p></div></div>`,
    );
    const textNode = root.querySelector("p")!.firstChild as Text;
    const sel = select(textNode, 3, textNode, 3);
    expect(captureSelectionQuote(sel, root)).toBeNull();
  });

  it("rejects whitespace-only selections", () => {
    const root = mount(
      `<div data-item-id="a1"><div data-quotable="true"><p>Hello <strong>bold</strong> <code>code</code> world</p></div></div>`,
    );
    const p = root.querySelector("p")!;
    const spaceNode = p.childNodes[2] as Text;
    const sel = select(spaceNode, 0, spaceNode, 1);
    expect(sel.toString()).toBe(" ");
    expect(captureSelectionQuote(sel, root)).toBeNull();
  });

  it("rejects selections outside any [data-quotable] container", () => {
    const root = mount(
      `<p class="outside">not quotable text</p><div data-item-id="a1"><div data-quotable="true"><p>Hello world</p></div></div>`,
    );
    const outside = root.querySelector(".outside")!.firstChild as Text;
    const sel = select(outside, 0, outside, 12);
    expect(captureSelectionQuote(sel, root)).toBeNull();
  });

  it("rejects selections spanning two [data-item-id] elements", () => {
    const root = mount(
      `<div data-item-id="a1"><div data-quotable="true"><p>first item</p></div></div>` +
        `<div data-item-id="b2"><div data-quotable="true"><p>second item</p></div></div>`,
    );
    const first = root.querySelector('[data-item-id="a1"] p')!.firstChild as Text;
    const second = root.querySelector('[data-item-id="b2"] p')!.firstChild as Text;
    const sel = select(first, 6, second, 6);
    expect(sel.toString()).toBe("itemsecond");
    expect(captureSelectionQuote(sel, root)).toBeNull();
  });

  it("rejects a null selection", () => {
    const root = mount(`<div data-item-id="a1"><div data-quotable="true"><p>Hello</p></div></div>`);
    expect(captureSelectionQuote(null, root)).toBeNull();
  });
});

describe("resolveQuoteRange", () => {
  function mountMessage(): { itemEl: HTMLElement; textNode: Text } {
    const root = mount(
      `<div data-item-id="m1"><div data-quotable="true"><p>foo bar foo baz foo</p></div></div>`,
    );
    const itemEl = root.querySelector('[data-item-id="m1"]') as HTMLElement;
    const textNode = itemEl.querySelector("p")!.firstChild as Text;
    return { itemEl, textNode };
  }

  it("hits an exact textOffset match first even when context points elsewhere", () => {
    const { itemEl, textNode } = mountMessage();
    // "foo" at 0, 8, 16. Context " bar" points at offset 8, but textOffset 0 matches exactly.
    const range = resolveQuoteRange(itemEl, { text: "foo", prefix: "bar ", suffix: " bar", textOffset: 0 });
    expect(range).not.toBeNull();
    expect(range!.startContainer).toBe(textNode);
    expect(range!.startOffset).toBe(0);
    expect(range!.endOffset).toBe(3);
    expect(range!.toString()).toBe("foo");
  });

  it("uses textOffset directly when the slice matches", () => {
    const { itemEl } = mountMessage();
    const range = resolveQuoteRange(itemEl, { text: "foo", textOffset: 8 });
    expect(range).not.toBeNull();
    expect(range!.startOffset).toBe(8);
    expect(range!.endOffset).toBe(11);
    expect(range!.toString()).toBe("foo");
  });

  it("disambiguates repeated phrase by prefix and suffix when textOffset is omitted", () => {
    const { itemEl, textNode } = mountMessage();
    const range = resolveQuoteRange(itemEl, { text: "foo", prefix: "bar ", suffix: " baz" });
    expect(range).not.toBeNull();
    expect(range!.startContainer).toBe(textNode);
    expect(range!.startOffset).toBe(8);
    expect(range!.endOffset).toBe(11);
    expect(range!.toString()).toBe("foo");
  });

  it("falls back to prefix/suffix scoring when textOffset is shifted and no longer matches", () => {
    const { itemEl, textNode } = mountMessage();
    // Offset 4 points at "bar", not "foo", so exact matching fails and context decides.
    const range = resolveQuoteRange(itemEl, {
      text: "foo",
      prefix: "bar ",
      suffix: " baz",
      textOffset: 4,
    });
    expect(range).not.toBeNull();
    expect(range!.startContainer).toBe(textNode);
    expect(range!.startOffset).toBe(8);
    expect(range!.toString()).toBe("foo");
  });

  it("picks the occurrence whose preceding text best matches the prefix", () => {
    const { itemEl } = mountMessage();
    const range = resolveQuoteRange(itemEl, { text: "foo", prefix: "baz " });
    expect(range).not.toBeNull();
    expect(range!.startOffset).toBe(16);
    expect(range!.endOffset).toBe(19);
  });

  it("returns null when the quoted text does not occur", () => {
    const { itemEl } = mountMessage();
    expect(resolveQuoteRange(itemEl, { text: "qux", textOffset: 0 })).toBeNull();
  });

  it("maps a match back to a Range spanning multiple text nodes", () => {
    const root = mount(
      `<div data-item-id="m2"><div data-quotable="true"><p>alpha <strong>beta</strong> gamma alpha <em>beta</em> gamma</p></div></div>`,
    );
    const itemEl = root.querySelector('[data-item-id="m2"]') as HTMLElement;
    const range = resolveQuoteRange(itemEl, { text: "beta gamma", prefix: "alpha " });
    expect(range).not.toBeNull();
    expect(range!.toString()).toBe("beta gamma");
    // The first occurrence crosses <strong> and the following text node.
    const strongText = itemEl.querySelector("strong")!.firstChild as Text;
    expect(range!.startContainer).toBe(strongText);
    expect(range!.startOffset).toBe(0);
    expect(range!.endContainer.nodeType).toBe(Node.TEXT_NODE);
    expect(range!.toString()).toBe("beta gamma");
  });
});

describe("computeRelativeRects", () => {
  it("converts client rects to container-relative rects including scroll offsets and drops empty rects", () => {
    const root = mount(`<div id="container"><p>text for rects</p></div>`);
    const container = root.querySelector("#container") as HTMLElement;
    container.scrollLeft = 10;
    container.scrollTop = 5;
    container.getBoundingClientRect = () =>
      ({
        left: 100,
        top: 50,
        width: 300,
        height: 200,
        right: 400,
        bottom: 250,
        x: 100,
        y: 50,
        toJSON: () => ({}),
      }) as DOMRect;

    const range = document.createRange();
    range.selectNodeContents(container.querySelector("p")!.firstChild as Text);
    const rawRects = [
      { left: 110, top: 60, width: 40, height: 16 },
      { left: 120, top: 80, width: 0, height: 16 },
      { left: 100, top: 70, width: 30, height: 0 },
      { left: 150, top: 100, width: 25, height: 20 },
    ];
    Object.defineProperty(range, "getClientRects", {
      configurable: true,
      value: () => rawRects as unknown as DOMRectList,
    });

    const rects = computeRelativeRects(range, container);
    expect(rects).toEqual([
      { left: 20, top: 15, width: 40, height: 16 },
      { left: 60, top: 55, width: 25, height: 20 },
    ]);
  });
});
