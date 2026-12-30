/** @vitest-environment jsdom */
import { StrictMode } from "react";
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render } from "@testing-library/react";
import { I18nProvider, setActiveLocale } from "../../lib/i18n";
import { CodeFileView, type CodeFileViewProps } from "./CodeFileView";

afterEach(() => {
  cleanup();
  setActiveLocale("zh-CN");
});

const baseProps: CodeFileViewProps = {
  path: "src/main.ts",
  content: "const x = 1;\nexport default x;",
  draft: "const x = 1;\nexport default x;",
  onDraftChange: () => {},
  editing: false,
  onEnterEdit: () => {},
  wordWrap: false,
  onSave: () => {},
  saving: false,
};

function renderView(overrides: Partial<CodeFileViewProps> = {}) {
  const props: CodeFileViewProps = { ...baseProps, ...overrides };
  const view = render(
    <I18nProvider language="en">
      <CodeFileView {...props} />
    </I18nProvider>,
  );
  return { ...view, props };
}

function textareaOf(container: HTMLElement): HTMLTextAreaElement {
  const el = container.querySelector<HTMLTextAreaElement>("textarea");
  if (!el) throw new Error("textarea not rendered");
  return el;
}

describe("CodeFileView", () => {
  it("renders syntax-highlighted lines with line numbers in read-only mode", () => {
    const { container } = renderView();

    const root = container.querySelector<HTMLElement>("[data-file-view='code']");
    expect(root).not.toBeNull();
    expect(root!.getAttribute("data-highlighted")).toBe("true");
    expect(root!.getAttribute("data-language")).toBe("typescript");
    expect(container.querySelector("textarea")).toBeNull();

    const lines = container.querySelectorAll<HTMLElement>("[data-code-line]");
    expect(lines).toHaveLength(2);
    expect(lines[0].querySelector("[data-line-number]")?.textContent).toBe("1");
    expect(lines[1].querySelector("[data-line-number]")?.textContent).toBe("2");

    const keyword = lines[0].querySelector(".hljs-keyword");
    expect(keyword?.textContent).toBe("const");
    expect(lines[1].textContent).toContain("export default x;");
  });

  it("calls onEnterEdit when the read-only code area is double-clicked", () => {
    const onEnterEdit = vi.fn();
    const { container } = renderView({ onEnterEdit });
    const root = container.querySelector<HTMLElement>("[data-file-view='code']")!;

    fireEvent.doubleClick(root);
    expect(onEnterEdit).toHaveBeenCalledTimes(1);
  });

  it("applies whitespace-pre-wrap only when wordWrap is enabled", () => {
    const { container, rerender } = renderView({ wordWrap: false });
    const content = () => container.querySelector<HTMLElement>("[data-code-content]")!;
    expect(content().className.split(/\s+/)).toContain("whitespace-pre");
    expect(content().className).not.toContain("whitespace-pre-wrap");

    rerender(
      <I18nProvider language="en">
        <CodeFileView {...baseProps} wordWrap />
      </I18nProvider>,
    );
    expect(content().className).toContain("whitespace-pre-wrap");
  });

  it("falls back to escaped plain text when the mapped language is not registered", () => {
    // Dockerfile 映射到 `dockerfile`，但该语言未注册进当前 hljs 实例。
    const { container } = renderView({
      path: "Dockerfile",
      content: "<b>FROM alpine</b>\nRUN echo hi",
      draft: "<b>FROM alpine</b>\nRUN echo hi",
    });

    const root = container.querySelector<HTMLElement>("[data-file-view='code']")!;
    expect(root.getAttribute("data-language")).toBe("dockerfile");
    expect(root.getAttribute("data-highlighted")).toBe("false");
    expect(container.querySelector(".hljs-keyword")).toBeNull();
    expect(container.querySelector("b")).toBeNull();

    const first = container.querySelectorAll<HTMLElement>("[data-code-content]")[0];
    expect(first.innerHTML).toBe("&lt;b&gt;FROM alpine&lt;/b&gt;");
    expect(first.textContent).toBe("<b>FROM alpine</b>");
  });

  it("falls back to plain text above 200 KiB for snappy rendering", () => {
    const huge = "const x = 1;".repeat(18000); // 216000 bytes > 200 KiB
    const { container } = renderView({ path: "src/main.ts", content: huge, draft: huge });

    const root = container.querySelector<HTMLElement>("[data-file-view='code']")!;
    expect(root.getAttribute("data-highlighted")).toBe("false");
    expect(container.querySelector(".hljs-keyword")).toBeNull();
    expect(container.querySelector("[data-code-line]")?.textContent).toContain("const x = 1;");
  });

  it("renders a monospace textarea bound to draft while editing", () => {
    const onDraftChange = vi.fn();
    const { container } = renderView({ editing: true, draft: "let a = 1;", onDraftChange });

    const textarea = textareaOf(container);
    expect(textarea.value).toBe("let a = 1;");
    expect(textarea.getAttribute("spellcheck")).toBe("false");
    expect(textarea.className).toContain("font-mono");
    expect(container.querySelector("[data-code-line]")).toBeNull();

    fireEvent.change(textarea, { target: { value: "let a = 2;" } });
    expect(onDraftChange).toHaveBeenCalledWith("let a = 2;");
  });

  it("inserts two spaces on Tab in edit mode and keeps the caret after the indent", () => {
    const { container } = renderView({ editing: true, draft: "ab" });
    const textarea = textareaOf(container);
    textarea.setSelectionRange(1, 1);

    const notCancelled = fireEvent.keyDown(textarea, { key: "Tab" });
    expect(notCancelled).toBe(false);
    expect(textarea.value).toBe("a  b");
    expect(textarea.selectionStart).toBe(3);
    expect(textarea.selectionEnd).toBe(3);
  });

  it("calls onSave on Cmd+S and Ctrl+S in edit mode", () => {
    const onSave = vi.fn();
    const { container } = renderView({ editing: true, onSave });
    const textarea = textareaOf(container);

    const metaNotCancelled = fireEvent.keyDown(textarea, { key: "s", metaKey: true });
    expect(metaNotCancelled).toBe(false);
    expect(onSave).toHaveBeenCalledTimes(1);

    const ctrlNotCancelled = fireEvent.keyDown(textarea, { key: "s", ctrlKey: true });
    expect(ctrlNotCancelled).toBe(false);
    expect(onSave).toHaveBeenCalledTimes(2);

    fireEvent.keyDown(textarea, { key: "s" });
    expect(onSave).toHaveBeenCalledTimes(2);
  });

  describe("CodeFileView jumpLine", () => {
    const originalScrollIntoView = Element.prototype.scrollIntoView;

    afterEach(() => {
      Element.prototype.scrollIntoView = originalScrollIntoView;
      vi.useRealTimers();
    });

    it("highlights the target line, scrolls it into view, and clears after 2 seconds", () => {
      vi.useFakeTimers();
      const scrollIntoView = vi.fn();
      Element.prototype.scrollIntoView = scrollIntoView;
      const lines = "line1\nline2\nline3\nline4\nline5";
      const { container } = renderView({
        content: lines,
        draft: lines,
        jumpLine: { line: 3, nonce: 1 },
      });

      const target = container.querySelector<HTMLElement>("[data-line-num='3']");
      expect(target).not.toBeNull();
      expect(target!.getAttribute("data-highlighted-line")).toBe("true");
      expect(container.querySelectorAll("[data-highlighted-line='true']")).toHaveLength(1);
      expect(scrollIntoView).toHaveBeenCalledTimes(1);

      act(() => {
        vi.advanceTimersByTime(2000);
      });
      expect(container.querySelector("[data-highlighted-line='true']")).toBeNull();
    });

    it("does not latch the jump before content loads, then jumps when lines grow", () => {
      const scrollIntoView = vi.fn();
      Element.prototype.scrollIntoView = scrollIntoView;
      const { container, rerender } = renderView({
        content: "",
        draft: "",
        jumpLine: { line: 3, nonce: 1 },
      });
      expect(
        container.querySelector("[data-line-num='1']")?.getAttribute("data-highlighted-line"),
      ).toBe("true");

      const lines = "line1\nline2\nline3\nline4";
      rerender(
        <I18nProvider language="en">
          <CodeFileView
            {...baseProps}
            content={lines}
            draft={lines}
            jumpLine={{ line: 3, nonce: 1 }}
          />
        </I18nProvider>,
      );
      expect(
        container.querySelector("[data-line-num='3']")?.getAttribute("data-highlighted-line"),
      ).toBe("true");
      expect(container.querySelectorAll("[data-highlighted-line='true']")).toHaveLength(1);
      expect(scrollIntoView).toHaveBeenCalledTimes(2);
    });

    it("re-jumps to the true line once stale short content grows past the target", () => {
      const scrollIntoView = vi.fn();
      Element.prototype.scrollIntoView = scrollIntoView;
      const short = "line1\nline2";
      const { container, rerender } = renderView({
        content: short,
        draft: short,
        jumpLine: { line: 5, nonce: 1 },
      });
      expect(
        container.querySelector("[data-line-num='2']")?.getAttribute("data-highlighted-line"),
      ).toBe("true");

      const grown = "line1\nline2\nline3\nline4\nline5\nline6";
      rerender(
        <I18nProvider language="en">
          <CodeFileView
            {...baseProps}
            content={grown}
            draft={grown}
            jumpLine={{ line: 5, nonce: 1 }}
          />
        </I18nProvider>,
      );
      expect(
        container.querySelector("[data-line-num='5']")?.getAttribute("data-highlighted-line"),
      ).toBe("true");
      expect(container.querySelectorAll("[data-highlighted-line='true']")).toHaveLength(1);
      expect(scrollIntoView).toHaveBeenCalledTimes(2);

      // 已精确落点后，后续无关的行数增长不得重复触发跳转。
      const more = `${grown}\nline7`;
      rerender(
        <I18nProvider language="en">
          <CodeFileView
            {...baseProps}
            content={more}
            draft={more}
            jumpLine={{ line: 5, nonce: 1 }}
          />
        </I18nProvider>,
      );
      expect(scrollIntoView).toHaveBeenCalledTimes(2);
      expect(
        container.querySelector("[data-line-num='5']")?.getAttribute("data-highlighted-line"),
      ).toBe("true");
    });

    it("clamps an out-of-range jumpLine target to the last line", () => {
      Element.prototype.scrollIntoView = vi.fn();
      const { container } = renderView({ jumpLine: { line: 99, nonce: 1 } });
      const rows = container.querySelectorAll<HTMLElement>("[data-code-line]");
      expect(rows).toHaveLength(2);
      expect(rows[1].getAttribute("data-line-num")).toBe("2");
      expect(rows[1].getAttribute("data-highlighted-line")).toBe("true");
    });

    it("clamps a non-positive jumpLine target to the first line", () => {
      Element.prototype.scrollIntoView = vi.fn();
      const { container } = renderView({ jumpLine: { line: 0, nonce: 1 } });
      const rows = container.querySelectorAll<HTMLElement>("[data-code-line]");
      expect(rows[0].getAttribute("data-line-num")).toBe("1");
      expect(rows[0].getAttribute("data-highlighted-line")).toBe("true");
    });

    it("re-highlights the new target when jumpLine nonce changes", () => {
      Element.prototype.scrollIntoView = vi.fn();
      const lines = "line1\nline2\nline3";
      const { container, rerender } = renderView({
        content: lines,
        draft: lines,
        jumpLine: { line: 2, nonce: 1 },
      });
      expect(
        container.querySelector("[data-line-num='2']")?.getAttribute("data-highlighted-line"),
      ).toBe("true");

      rerender(
        <I18nProvider language="en">
          <CodeFileView
            {...baseProps}
            content={lines}
            draft={lines}
            jumpLine={{ line: 3, nonce: 2 }}
          />
        </I18nProvider>,
      );
      expect(
        container.querySelector("[data-line-num='2']")?.getAttribute("data-highlighted-line"),
      ).toBeNull();
      expect(
        container.querySelector("[data-line-num='3']")?.getAttribute("data-highlighted-line"),
      ).toBe("true");
    });

    it("does not scroll or highlight while editing", () => {
      const scrollIntoView = vi.fn();
      Element.prototype.scrollIntoView = scrollIntoView;
      const lines = "line1\nline2\nline3";
      const { container } = renderView({
        content: lines,
        draft: lines,
        editing: true,
        jumpLine: { line: 2, nonce: 1 },
      });
      expect(container.querySelector("textarea")).not.toBeNull();
      expect(container.querySelector("[data-highlighted-line]")).toBeNull();
      expect(scrollIntoView).not.toHaveBeenCalled();
    });

    it("clears the jump highlight after 2 seconds under StrictMode", () => {
      vi.useFakeTimers();
      Element.prototype.scrollIntoView = vi.fn();
      const lines = "line1\nline2\nline3";
      const { container } = render(
        <StrictMode>
          <I18nProvider language="en">
            <CodeFileView
              {...baseProps}
              content={lines}
              draft={lines}
              jumpLine={{ line: 2, nonce: 1 }}
            />
          </I18nProvider>
        </StrictMode>,
      );
      expect(
        container.querySelector("[data-line-num='2']")?.getAttribute("data-highlighted-line"),
      ).toBe("true");
      act(() => {
        vi.advanceTimersByTime(2000);
      });
      expect(container.querySelector("[data-highlighted-line='true']")).toBeNull();
    });
  });
});
