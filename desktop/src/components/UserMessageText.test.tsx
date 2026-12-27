/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach, beforeEach } from "vitest";
import { render, cleanup } from "@testing-library/react";
import { openUrl } from "@tauri-apps/plugin-opener";
import { UserMessageText } from "./UserMessageText";
import type { InlineLink } from "../lib/protocol";
import { restoreTauriHost, stubTauriHost } from "../test/tauriHost";

vi.mock("@tauri-apps/plugin-opener", () => ({
  openUrl: vi.fn().mockResolvedValue(undefined),
}));

afterEach(() => {
  cleanup();
  restoreTauriHost();
});
beforeEach(() => {
  // 模拟 Tauri 桌面壳：外链走原生 opener。
  stubTauriHost();
  vi.mocked(openUrl).mockClear();
});

/** Wire offsets are UTF-8 bytes; test helpers work in UTF-16 string indices. */
function byteOffset(text: string, utf16: number): number {
  return new TextEncoder().encode(text.slice(0, utf16)).length;
}

function wireLink(text: string, token: string, url: string): InlineLink {
  const start = text.indexOf(token);
  if (start < 0) throw new Error(`token not found: ${token}`);
  return {
    start: byteOffset(text, start),
    end: byteOffset(text, start + token.length),
    url,
  };
}

describe("UserMessageText", () => {
  it("renders plain text unchanged when there are no links", () => {
    const { container } = render(<UserMessageText text="hello world" />);
    expect(container.textContent).toBe("hello world");
    expect(container.querySelectorAll("a").length).toBe(0);
    expect(container.querySelectorAll("mark").length).toBe(0);
  });

  it("supports query highlighting on plain text without links", () => {
    const { container } = render(<UserMessageText text="a foo b foo" query="foo" />);
    const hits = container.querySelectorAll("mark.search-hit");
    expect(hits.length).toBe(2);
    expect(hits[0].textContent).toBe("foo");
    expect(container.textContent).toBe("a foo b foo");
  });

  it("splits text around multiple links with Chinese and emoji (UTF-8 wire offsets)", () => {
    const text = "请看 @文档😀 与 @Spec 吧";
    const links = [
      wireLink(text, "@Spec", "https://spec.example.com/doc"),
      wireLink(text, "@文档😀", "https://docs.example.com/a?q=1"),
    ];
    const { container } = render(<UserMessageText text={text} links={links} />);

    const anchors = container.querySelectorAll('a[data-testid="user-inline-link"]');
    expect(anchors.length).toBe(2);
    expect(anchors[0].getAttribute("href")).toBe("https://docs.example.com/a?q=1");
    expect(anchors[0].getAttribute("title")).toBe("https://docs.example.com/a?q=1");
    expect(anchors[0].textContent).toBe("@文档😀");
    expect(anchors[1].getAttribute("href")).toBe("https://spec.example.com/doc");
    expect(anchors[1].textContent).toBe("@Spec");

    // Surrounding text (including the spaces and emoji) stays intact and in order.
    expect(container.textContent).toBe(text);
  });

  it("opens http(s) links via the opener and prevents default navigation", () => {
    const text = "see @Spec now";
    const links = [wireLink(text, "@Spec", "https://example.com/spec")];
    const { container } = render(<UserMessageText text={text} links={links} />);
    const anchor = container.querySelector('a[data-testid="user-inline-link"]')!;
    expect(anchor).not.toBeNull();

    const ev = new MouseEvent("click", { bubbles: true, cancelable: true });
    anchor.dispatchEvent(ev);

    expect(ev.defaultPrevented).toBe(true);
    expect(openUrl).toHaveBeenCalledTimes(1);
    expect(openUrl).toHaveBeenCalledWith("https://example.com/spec");
  });

  it("highlights query matches inside link text", () => {
    const text = "read @Spec today";
    const links = [wireLink(text, "@Spec", "https://example.com/spec")];
    const { container } = render(<UserMessageText text={text} links={links} query="Spec" />);
    const anchor = container.querySelector('a[data-testid="user-inline-link"]')!;
    expect(anchor).not.toBeNull();
    const marks = anchor.querySelectorAll("mark.search-hit");
    expect(marks.length).toBe(1);
    expect(marks[0].textContent).toBe("Spec");
    expect(container.textContent).toBe(text);
  });

  it("uses surface-readable link styling when tone is surface", () => {
    const text = "see doc";
    const { getByTestId } = render(
      <UserMessageText
        text={text}
        links={[{ start: 4, end: 7, url: "https://example.com" }]}
        tone="surface"
      />,
    );
    const link = getByTestId("user-inline-link");
    expect(link.className).toContain("bg-raised/80");
    expect(link.className).not.toContain("bg-white/20");
  });

  it("degrades safely on out-of-range, overlapping, and disallowed-scheme links", () => {
    const text = "hello @Doc world";
    const doc = wireLink(text, "@Doc", "https://example.com/doc");
    const bad: InlineLink[] = [
      { start: 0, end: 999, url: "https://example.com/out-of-range" },
      { start: -5, end: 2, url: "https://example.com/negative" },
      { start: doc.start, end: doc.end, url: "javascript:alert(1)" },
      { start: doc.start, end: doc.end, url: "data:text/html,hi" },
      doc,
      // overlaps the valid @Doc link; must be dropped (earlier kept)
      { start: doc.start + 1, end: doc.end, url: "https://example.com/overlap" },
    ];
    let container!: HTMLElement;
    expect(() => {
      ({ container } = render(<UserMessageText text={text} links={bad} />));
    }).not.toThrow();

    const anchors = container.querySelectorAll('a[data-testid="user-inline-link"]');
    expect(anchors.length).toBe(1);
    expect(anchors[0].getAttribute("href")).toBe("https://example.com/doc");
    expect(anchors[0].textContent).toBe("@Doc");
    expect(container.textContent).toBe(text);
  });
});
