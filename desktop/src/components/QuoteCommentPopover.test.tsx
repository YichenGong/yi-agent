/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, fireEvent, cleanup } from "@testing-library/react";
import { QuoteCommentPopover } from "./QuoteCommentPopover";

/** 原文高亮矩形的包围盒（`Range.getBoundingClientRect()` 的形状）。 */
const ANCHOR = { top: 200, bottom: 220, left: 100, width: 100, height: 20 };
const EXCERPT = "被引用的原文片段";

function renderPopover(overrides: Partial<Parameters<typeof QuoteCommentPopover>[0]> = {}) {
  const props = {
    anchorRect: ANCHOR,
    excerpt: EXCERPT,
    initialComment: "",
    onSave: vi.fn(),
    onCancel: vi.fn(),
    onDelete: vi.fn(),
    ...overrides,
  };
  render(<QuoteCommentPopover {...props} />);
  return props;
}

afterEach(cleanup);

describe("QuoteCommentPopover", () => {
  it("pre-fills initialComment and auto-focuses the textarea", () => {
    renderPopover({ initialComment: "请解释这一点" });

    const textarea = screen.getByPlaceholderText(
      "添加针对这段内容的评论或要求（可选）…",
    ) as HTMLTextAreaElement;
    expect(textarea.value).toBe("请解释这一点");
    expect(document.activeElement).toBe(textarea);
  });

  it("renders the excerpt with the full text as a tooltip", () => {
    renderPopover();
    expect(screen.getByText(EXCERPT).getAttribute("title")).toBe(EXCERPT);
  });

  it("saves the trimmed comment when clicking 保存", () => {
    const { onSave } = renderPopover();
    const textarea = screen.getByPlaceholderText(
      "添加针对这段内容的评论或要求（可选）…",
    );

    fireEvent.change(textarea, { target: { value: "  补充要求  " } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    expect(onSave).toHaveBeenCalledWith("补充要求");
    expect(onSave).toHaveBeenCalledTimes(1);
  });

  it("passes undefined when the field is blank or whitespace only", () => {
    const { onSave } = renderPopover({ initialComment: "旧评论" });
    const textarea = screen.getByPlaceholderText(
      "添加针对这段内容的评论或要求（可选）…",
    ) as HTMLTextAreaElement;

    fireEvent.change(textarea, { target: { value: "   " } });
    fireEvent.click(screen.getByRole("button", { name: "保存" }));

    expect(onSave).toHaveBeenCalledWith(undefined);
  });

  it("saves on Cmd+Enter and Ctrl+Enter but not on plain Enter", () => {
    const { onSave } = renderPopover();
    const textarea = screen.getByPlaceholderText(
      "添加针对这段内容的评论或要求（可选）…",
    );
    fireEvent.change(textarea, { target: { value: "问题" } });

    fireEvent.keyDown(document, { key: "Enter" });
    expect(onSave).not.toHaveBeenCalled();

    fireEvent.keyDown(document, { key: "Enter", metaKey: true });
    expect(onSave).toHaveBeenCalledWith("问题");

    fireEvent.keyDown(document, { key: "Enter", ctrlKey: true });
    expect(onSave).toHaveBeenCalledTimes(2);
  });

  it("cancels without saving when clicking 取消", () => {
    const { onCancel, onSave } = renderPopover({ initialComment: "已保存" });
    const textarea = screen.getByPlaceholderText(
      "添加针对这段内容的评论或要求（可选）…",
    );
    fireEvent.change(textarea, { target: { value: "未保存的草稿" } });
    fireEvent.click(screen.getByRole("button", { name: "取消" }));

    expect(onCancel).toHaveBeenCalledTimes(1);
    expect(onSave).not.toHaveBeenCalled();
  });

  it("cancels on Escape", () => {
    const { onCancel } = renderPopover();

    fireEvent.keyDown(document, { key: "Escape" });
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("cancels on outside mousedown but not on inside mousedown", () => {
    const { onCancel } = renderPopover();

    fireEvent.mouseDown(screen.getByPlaceholderText("添加针对这段内容的评论或要求（可选）…"));
    expect(onCancel).not.toHaveBeenCalled();

    fireEvent.mouseDown(document.body);
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("calls onDelete from the trash icon button labeled 删除引用", () => {
    const { onDelete, onCancel, onSave } = renderPopover();

    fireEvent.click(screen.getByRole("button", { name: "删除引用" }));
    expect(onDelete).toHaveBeenCalledTimes(1);
    expect(onCancel).not.toHaveBeenCalled();
    expect(onSave).not.toHaveBeenCalled();
  });

  it("renders the source-unavailable notice only when sourceUnavailable is true", () => {
    const { unmount } = render(
      <QuoteCommentPopover
        anchorRect={ANCHOR}
        excerpt={EXCERPT}
        onSave={() => {}}
        onCancel={() => {}}
        onDelete={() => {}}
      />,
    );
    expect(screen.queryByText("原文不在当前视图中，仍可编辑或删除批注")).toBeNull();
    unmount();

    renderPopover({ sourceUnavailable: true });
    expect(screen.getByText("原文不在当前视图中，仍可编辑或删除批注")).toBeTruthy();
  });

  describe("positioning", () => {
    it("anchors to the right of the selection when there is room", () => {
      renderPopover();
      const popover = screen.getByTestId("quote-comment-popover");
      expect(popover.getAttribute("data-placement")).toBe("right");
      // 默认测宽 320：left = 100 + 100 + 8 = 208；top = anchor.top = 200。
      expect(popover.style.left).toBe("208px");
      expect(popover.style.top).toBe("200px");
    });

    it("flips below and clamps when the right side overflows the viewport", () => {
      renderPopover({
        anchorRect: { top: 200, bottom: 220, left: 900, width: 80, height: 20 },
      });
      const popover = screen.getByTestId("quote-comment-popover");
      expect(popover.getAttribute("data-placement")).toBe("below");
      // 视口 1024：右侧放不下 → 翻到下方，left 由选区中心居中并被钳到
      // 上限 1024 - 320 - 12 = 692；top = anchor.bottom + 8 = 228。
      expect(popover.style.left).toBe("692px");
      expect(popover.style.top).toBe("228px");
    });
  });
});
