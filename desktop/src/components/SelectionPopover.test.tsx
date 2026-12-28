/** @vitest-environment jsdom */
import { describe, it, expect, vi, afterEach } from "vitest";
import { render, screen, fireEvent, cleanup } from "@testing-library/react";
import { SelectionPopover } from "./SelectionPopover";

/** 选区包围盒（`Range.getBoundingClientRect()` 的形状）。 */
const ANCHOR = { top: 200, bottom: 220, left: 500, width: 100, height: 20 };

function renderPopover(overrides: Partial<Parameters<typeof SelectionPopover>[0]> = {}) {
  const props = {
    anchorRect: ANCHOR,
    canAskSide: true,
    onAddToChat: vi.fn(),
    onAskInSideChat: vi.fn(),
    onDismiss: vi.fn(),
    ...overrides,
  };
  render(<SelectionPopover {...props} />);
  return props;
}

afterEach(cleanup);

describe("SelectionPopover", () => {
  it("renders both actions and triggers their callbacks", () => {
    const { onAddToChat, onAskInSideChat } = renderPopover();

    fireEvent.click(screen.getByRole("button", { name: "添加到对话" }));
    expect(onAddToChat).toHaveBeenCalledTimes(1);

    fireEvent.click(screen.getByRole("button", { name: "在侧边聊天中提问" }));
    expect(onAskInSideChat).toHaveBeenCalledTimes(1);
  });

  it("disables the side-chat action when canAskSide is false", () => {
    const { onAskInSideChat } = renderPopover({ canAskSide: false });

    const askButton = screen.getByRole("button", {
      name: "在侧边聊天中提问",
    }) as HTMLButtonElement;
    expect(askButton.disabled).toBe(true);
    fireEvent.click(askButton);
    expect(onAskInSideChat).not.toHaveBeenCalled();

    // 主操作仍可用。
    expect(
      (screen.getByRole("button", { name: "添加到对话" }) as HTMLButtonElement).disabled,
    ).toBe(false);
  });

  it("dismisses when Escape is pressed", () => {
    const { onDismiss } = renderPopover();

    fireEvent.keyDown(document, { key: "Escape" });
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });

  it("dismisses on outside mousedown but not on inside mousedown", () => {
    const { onDismiss } = renderPopover();

    fireEvent.mouseDown(screen.getByRole("button", { name: "添加到对话" }));
    expect(onDismiss).not.toHaveBeenCalled();

    fireEvent.mouseDown(document.body);
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });

  it("prevents default on mousedown so the browser selection survives the click", () => {
    renderPopover();

    // fireEvent 返回 false 表示事件被 preventDefault（默认行为被阻止）。
    const notPrevented = fireEvent.mouseDown(
      screen.getByRole("button", { name: "添加到对话" }),
    );
    expect(notPrevented).toBe(false);
  });

  it("removes its global listeners on unmount", () => {
    const onDismiss = vi.fn();
    const { unmount } = render(
      <SelectionPopover
        anchorRect={ANCHOR}
        canAskSide
        onAddToChat={() => {}}
        onAskInSideChat={() => {}}
        onDismiss={onDismiss}
      />,
    );
    unmount();

    fireEvent.keyDown(document, { key: "Escape" });
    fireEvent.mouseDown(document.body);
    expect(onDismiss).not.toHaveBeenCalled();
  });

  describe("positioning", () => {
    it("sits 8px above the selection box by default", () => {
      renderPopover();
      const popover = screen.getByTestId("selection-popover");
      expect(popover.getAttribute("data-placement")).toBe("above");
      // 默认测宽 200 / 测高 36：left = 500 + 50 - 100 = 450；top = 200 - 36 - 8 = 156。
      expect(popover.style.left).toBe("450px");
      expect(popover.style.top).toBe("156px");
    });

    it("flips below the selection when there is not enough room above", () => {
      renderPopover({ anchorRect: { top: 40, bottom: 60, left: 500, width: 100, height: 20 } });
      const popover = screen.getByTestId("selection-popover");
      expect(popover.getAttribute("data-placement")).toBe("below");
      // top = bottom + 8 = 68
      expect(popover.style.top).toBe("68px");
    });

    it("keeps keyboard focus rings visible while preserving the pill shape", () => {
      renderPopover();
      const root = screen.getByTestId("selection-popover");
      // overflow-hidden 会裁掉 focus-visible 外轮廓，根节点不能带它。
      expect(root.className).not.toContain("overflow-hidden");

      const addButton = screen.getByRole("button", { name: "添加到对话" });
      const askButton = screen.getByRole("button", { name: "在侧边聊天中提问" });
      expect(addButton.className).toContain("focus-visible:outline-fg-subtle");
      expect(askButton.className).toContain("focus-visible:outline-fg-subtle");
      // 胶囊两端圆角由首尾按钮提供。
      expect(addButton.className).toContain("rounded-l-full");
      expect(askButton.className).toContain("rounded-r-full");
    });

    it("clamps horizontally inside the viewport", () => {
      // 视口默认 1024 宽，簇宽回退 200：左边缘下限 12、上限 1024 - 200 - 12 = 812。
      const { unmount } = render(
        <SelectionPopover
          anchorRect={{ top: 200, bottom: 220, left: -50, width: 20, height: 20 }}
          canAskSide
          onAddToChat={() => {}}
          onAskInSideChat={() => {}}
          onDismiss={() => {}}
        />,
      );
      expect(screen.getByTestId("selection-popover").style.left).toBe("12px");
      unmount();

      render(
        <SelectionPopover
          anchorRect={{ top: 200, bottom: 220, left: 1000, width: 20, height: 20 }}
          canAskSide
          onAddToChat={() => {}}
          onAskInSideChat={() => {}}
          onDismiss={() => {}}
        />,
      );
      expect(screen.getByTestId("selection-popover").style.left).toBe("812px");
    });
  });
});
